#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Count PostgreSQL protocol exchanges for the local service benchmark."""

import argparse
import asyncio
import os
import struct
import sys
from urllib.parse import urlsplit, urlunsplit


class WireCount:
    def __init__(self):
        self.connections = 0
        self.window = 0
        self.round_trips = 0

    def observer_frame(self, kind, payload, statements):
        if kind == b"P":
            statement, query, _ = payload.split(b"\0", 2)
            if b"FROM pg_stat_statements" in query:
                statements.add(statement)
        elif kind == b"B":
            _, statement, _ = payload.split(b"\0", 2)
            # The same observer statement brackets the measured worker window.
            if statement in statements:
                self.window += 1

    async def relay(self, host, port, client, client_writer):
        self.connections += 1
        # The benchmark opens its unpooled observer before opening either pool.
        observer = self.connections == 1
        server, server_writer = await asyncio.open_connection(host, port)

        async def upstream():
            startup_length = await client.readexactly(4)
            server_writer.write(startup_length + await client.readexactly(
                struct.unpack("!I", startup_length)[0] - 4
            ))
            statements = set()
            while True:
                header = await client.readexactly(5)
                payload = await client.readexactly(struct.unpack("!I", header[1:])[0] - 4)
                if observer:
                    self.observer_frame(header[:1], payload, statements)
                server_writer.write(header + payload)
                await server_writer.drain()

        async def downstream():
            authenticated = False
            while True:
                header = await server.readexactly(5)
                payload = await server.readexactly(struct.unpack("!I", header[1:])[0] - 4)
                # ReadyForQuery ends a simple query or extended-protocol Sync.
                # Skip the initial message that completes authentication.
                if header[:1] == b"Z":
                    if authenticated and not observer and self.window == 1:
                        self.round_trips += 1
                    authenticated = True
                client_writer.write(header + payload)
                await client_writer.drain()

        try:
            async with asyncio.TaskGroup() as tasks:
                tasks.create_task(upstream())
                tasks.create_task(downstream())
        except* (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            client_writer.close()
            server_writer.close()


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("test_binary", help="absolute path to the release service_queue test")
    parser.add_argument("--cpu", type=int, default=min(os.sched_getaffinity(0)))
    args = parser.parse_args()
    url = urlsplit(os.environ.get("RUNTRELL_TEST_DATABASE_URL", ""))
    if url.scheme not in ("postgres", "postgresql") or url.query or url.hostname != "127.0.0.1":
        parser.error("set RUNTRELL_TEST_DATABASE_URL to a disposable PostgreSQL URL at 127.0.0.1")
    count = WireCount()
    async with await asyncio.start_server(
        lambda reader, writer: count.relay(url.hostname, url.port or 5432, reader, writer),
        "127.0.0.1", 0,
    ) as proxy:
        port = proxy.sockets[0].getsockname()[1]
        credentials, separator, _ = url.netloc.rpartition("@")
        via_proxy = urlunsplit(
            url._replace(netloc=f"{credentials}{separator}127.0.0.1:{port}", query="sslmode=disable")
        )
        child = await asyncio.create_subprocess_exec(
            "taskset", "-c", str(args.cpu), args.test_binary,
            "--exact", "benchmark::postgres_service_benchmark",
            "--ignored", "--nocapture",
            env=dict(os.environ, RUNTRELL_TEST_DATABASE_URL=via_proxy),
        )
        status = await child.wait()
        if status:
            return status
        if count.window != 2 or count.round_trips == 0:
            raise RuntimeError("could not locate the benchmark's two PostgreSQL counter snapshots")
        operations = int(os.environ.get("RUNTRELL_BENCH_RUNS", "64"))
        print(
            f"postgres_wire_round_trips={count.round_trips} "
            f"postgres_wire_round_trips_per_operation={count.round_trips / operations:.2f}"
        )
        return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
