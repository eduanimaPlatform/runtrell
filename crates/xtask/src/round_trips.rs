// SPDX-License-Identifier: Apache-2.0
//! Counts PostgreSQL protocol exchanges for the local service benchmark.
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    thread,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct WireCount {
    window: AtomicUsize,
    round_trips: AtomicUsize,
}

impl WireCount {
    fn observer_frame(&self, kind: u8, payload: &[u8], statements: &mut HashSet<Vec<u8>>) {
        let mut fields = payload.split(|byte| *byte == 0);
        let (Some(first), Some(second)) = (fields.next(), fields.next()) else {
            return;
        };
        const SNAPSHOT: &[u8] = b"FROM pg_stat_statements";
        if kind == b'P' && second.windows(SNAPSHOT.len()).any(|text| text == SNAPSHOT) {
            statements.insert(first.to_vec());
        } else if kind == b'B' && statements.contains(second) {
            // The same observer statement brackets the measured worker window.
            self.window.fetch_add(1, SeqCst);
        }
    }
}

fn length(bytes: [u8; 4]) -> io::Result<usize> {
    (u32::from_be_bytes(bytes) as usize)
        .checked_sub(4)
        .ok_or_else(|| io::Error::other("invalid PostgreSQL frame"))
}

/// Reads one typed message; the header is kept in front of the payload.
fn frame(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut header = [0; 5];
    stream.read_exact(&mut header)?;
    let size = length([header[1], header[2], header[3], header[4]])?;
    let mut message = header.to_vec();
    message.resize(5 + size, 0);
    stream.read_exact(&mut message[5..])?;
    Ok(message)
}

fn upstream(
    mut client: impl Read,
    mut server: impl Write,
    observer: bool,
    count: &WireCount,
) -> io::Result<()> {
    let mut size = [0; 4];
    client.read_exact(&mut size)?;
    let mut startup = size.to_vec();
    startup.resize(4 + length(size)?, 0);
    client.read_exact(&mut startup[4..])?;
    server.write_all(&startup)?;
    let mut statements = HashSet::new();
    loop {
        let message = frame(&mut client)?;
        if observer {
            count.observer_frame(message[0], &message[5..], &mut statements);
        }
        server.write_all(&message)?;
    }
}

fn downstream(
    mut server: impl Read,
    mut client: impl Write,
    observer: bool,
    count: &WireCount,
) -> io::Result<()> {
    let mut authenticated = false;
    loop {
        let message = frame(&mut server)?;
        // ReadyForQuery ends a simple query or extended-protocol Sync.
        // Skip the initial message that completes authentication.
        if message[0] == b'Z' {
            if authenticated && !observer && count.window.load(SeqCst) == 1 {
                count.round_trips.fetch_add(1, SeqCst);
            }
            authenticated = true;
        }
        client.write_all(&message)?;
    }
}

fn relay(
    client: TcpStream,
    address: &str,
    observer: bool,
    count: Arc<WireCount>,
) -> io::Result<()> {
    let server = TcpStream::connect(address)?;
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let close = |streams: [&TcpStream; 2]| {
        for stream in streams {
            // The peer may have closed the connection already.
            let _ = stream.shutdown(Shutdown::Both);
        }
    };
    // Either direction ends the connection, so both sockets close with it.
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = upstream(&client, &server, observer, &count);
            close([&client, &server]);
        });
        let _ = downstream(&server, &client, observer, &count);
        close([&client, &server]);
    });
    Ok(())
}

/// Splits a local URL into the part before the address, the port and the path.
fn split_url(url: &str) -> Result<(String, u16, String)> {
    const EXPECTED: &str =
        "set RUNTRELL_TEST_DATABASE_URL to a disposable PostgreSQL URL at 127.0.0.1";
    let (scheme, rest) = url.split_once("://").ok_or(EXPECTED)?;
    if !matches!(scheme, "postgres" | "postgresql") || rest.contains(['?', '#']) {
        return Err(EXPECTED.into());
    }
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (credentials, address) = match authority.rsplit_once('@') {
        Some((credentials, address)) => (format!("{credentials}@"), address),
        None => (String::new(), authority),
    };
    let port = match address.strip_prefix("127.0.0.1").ok_or(EXPECTED)? {
        "" => 5432,
        port => port
            .strip_prefix(':')
            .and_then(|port| port.parse().ok())
            .ok_or(EXPECTED)?,
    };
    Ok((format!("{scheme}://{credentials}"), port, path.to_owned()))
}

fn default_cpu() -> Result<String> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .ok_or("cannot determine the allowed CPUs")?;
    let first = allowed.trim().split([',', '-']).next().unwrap_or_default();
    Ok(first.to_owned())
}

pub fn run(args: &[String]) -> Result<()> {
    let (binary, cpu) = match args {
        [binary] => (binary, default_cpu()?),
        [binary, flag, cpu] if flag == "--cpu" => (binary, cpu.clone()),
        _ => return Err("usage: postgres-round-trips <service_queue test> [--cpu N]".into()),
    };
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").unwrap_or_default();
    let (prefix, port, path) = split_url(&url)?;
    let count = Arc::new(WireCount::default());
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let proxy = listener.local_addr()?.port();
    let counter = count.clone();
    thread::spawn(move || {
        let address = format!("127.0.0.1:{port}");
        for (index, client) in listener.incoming().enumerate() {
            let Ok(client) = client else { continue };
            let (address, count) = (address.clone(), counter.clone());
            // The benchmark opens its unpooled observer before opening either pool.
            thread::spawn(move || {
                if let Err(error) = relay(client, &address, index == 0, count) {
                    eprintln!("proxy connection failed: {error}");
                }
            });
        }
    });
    let status = Command::new("taskset")
        .args(["-c", &cpu, binary])
        .args(["--exact", "benchmark::postgres_service_benchmark"])
        .args(["--ignored", "--nocapture"])
        .env(
            "RUNTRELL_TEST_DATABASE_URL",
            format!("{prefix}127.0.0.1:{proxy}{path}?sslmode=disable"),
        )
        .status()?;
    if !status.success() {
        return Err(format!("the benchmark failed: {status}").into());
    }
    let round_trips = count.round_trips.load(SeqCst);
    if count.window.load(SeqCst) != 2 || round_trips == 0 {
        return Err("could not locate the benchmark's two PostgreSQL counter snapshots".into());
    }
    let operations: f64 = match std::env::var("RUNTRELL_BENCH_RUNS") {
        Ok(runs) => runs.parse()?,
        Err(_) => 64.0,
    };
    println!(
        "postgres_wire_round_trips={round_trips} postgres_wire_round_trips_per_operation={:.2}",
        round_trips as f64 / operations
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut message = vec![kind];
        message.extend((payload.len() as u32 + 4).to_be_bytes());
        message.extend(payload);
        message
    }

    #[test]
    fn counts_worker_replies_between_the_two_snapshots() {
        let count = WireCount::default();
        let mut statements = HashSet::new();
        let worker = || {
            let replies = [
                message(b'Z', b"I"),
                message(b'D', b"x"),
                message(b'Z', b"I"),
            ]
            .concat();
            let mut out = Vec::new();
            assert!(downstream(&replies[..], &mut out, false, &count).is_err());
            assert_eq!(out, replies);
        };
        worker();
        assert_eq!(count.round_trips.load(SeqCst), 0);
        count.observer_frame(
            b'P',
            b"s1\0SELECT calls FROM pg_stat_statements\0\0\0",
            &mut statements,
        );
        count.observer_frame(b'P', b"s2\0SELECT 1\0\0\0", &mut statements);
        count.observer_frame(b'B', b"\0s2\0\0\0", &mut statements);
        assert_eq!(count.window.load(SeqCst), 0);
        count.observer_frame(b'B', b"\0s1\0\0\0", &mut statements);
        worker();
        assert_eq!(count.round_trips.load(SeqCst), 1);
        count.observer_frame(b'B', b"\0s1\0\0\0", &mut statements);
        worker();
        assert_eq!(count.window.load(SeqCst), 2);
        assert_eq!(count.round_trips.load(SeqCst), 1);
    }

    #[test]
    fn relays_the_startup_message_and_following_frames_unchanged() {
        let mut input = 8_u32.to_be_bytes().to_vec();
        input.extend(b"boot");
        input.extend(message(b'Q', b"SELECT 1\0"));
        let mut out = Vec::new();
        assert!(upstream(&input[..], &mut out, true, &WireCount::default()).is_err());
        assert_eq!(out, input);
        assert!(frame(&mut &[b'Q', 0, 0, 0, 3][..]).is_err());
    }

    #[test]
    fn accepts_only_local_urls_without_a_query() {
        assert_eq!(
            split_url("postgres://user:p@ss@127.0.0.1:6000/db").unwrap(),
            ("postgres://user:p@ss@".to_owned(), 6000, "/db".to_owned())
        );
        assert_eq!(split_url("postgresql://127.0.0.1/db").unwrap().1, 5432);
        for url in [
            "",
            "mysql://127.0.0.1/db",
            "postgres://localhost/db",
            "postgres://127.0.0.10/db",
            "postgres://127.0.0.1/db?sslmode=require",
        ] {
            assert!(split_url(url).is_err(), "{url}");
        }
    }
}
