// SPDX-License-Identifier: Apache-2.0
//! Verifies a consumer's locked Runtrell Git dependencies against this release.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn check(
    manifest: &serde_json::Value,
    lock: &str,
    url: &str,
    commit: &str,
    required: &[String],
) -> Result<String> {
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("commit must be a full lowercase Git SHA".into());
    }
    if url.contains(['?', '#']) || url.starts_with("git+") {
        return Err("git_url must be the bare Git repository URL".into());
    }
    let release = manifest["release"].as_str().ok_or("missing release")?;
    let crates = manifest["crates"]
        .as_array()
        .ok_or("missing crates")?
        .iter()
        .map(|name| name.as_str().ok_or("invalid crate name"))
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    let required: BTreeSet<_> = required.iter().map(String::as_str).collect();
    if required.is_empty() {
        return Err("list the Runtrell crates the consumer expects to use".into());
    }
    let unknown: Vec<_> = required.difference(&crates).copied().collect();
    if !unknown.is_empty() {
        return Err(format!("unknown Runtrell crates: {}", unknown.join(", ")).into());
    }
    let lock: toml::Table = lock
        .parse()
        .map_err(|error| format!("cannot read Cargo.lock: {error}"))?;
    let packages = match lock.get("package") {
        Some(packages) => packages.as_array().ok_or("invalid Cargo.lock")?.as_slice(),
        None => &[],
    };
    let mut errors = Vec::new();
    let mut seen = BTreeMap::new();
    for package in packages {
        let field = |name: &str| package.get(name).and_then(toml::Value::as_str);
        let name = field("name").ok_or("invalid Cargo.lock package")?;
        if !crates.contains(name) {
            continue;
        }
        *seen.entry(name).or_insert(0) += 1;
        if field("version") != Some(release) {
            errors.push(format!("{name}: expected release {release}"));
        }
        let matches = field("source")
            .and_then(|source| source.split_once('#'))
            .is_some_and(|(source, locked)| {
                locked == commit
                    && source
                        .strip_prefix("git+")
                        .and_then(|source| source.split_once("?rev="))
                        == Some((url, commit))
            });
        if !matches {
            errors.push(format!(
                "{name}: expected the selected Git URL, explicit rev and locked commit"
            ));
        }
    }
    for (name, count) in &seen {
        if *count > 1 {
            errors.push(format!("{name}: multiple locked copies"));
        }
    }
    for name in &required {
        if !seen.contains_key(name) {
            errors.push(format!("{name}: required crate is missing"));
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n").into());
    }
    let seen: Vec<_> = seen.into_keys().collect();
    Ok(format!(
        "Verified Runtrell {release} at {commit} ({})",
        seen.join(", ")
    ))
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let [lock, url, commit, required @ ..] = args else {
        return Err("usage: consumer-pin <Cargo.lock> <git url> <commit> <crate>...".into());
    };
    let manifest = std::fs::read_to_string(root.join("docs/adoption/release-manifest.json"))?;
    let lock =
        std::fs::read_to_string(lock).map_err(|error| format!("cannot read {lock}: {error}"))?;
    match check(
        &serde_json::from_str(&manifest)?,
        &lock,
        url,
        commit,
        required,
    ) {
        Ok(verified) => println!("{verified}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const URL: &str = "https://example.invalid/runtrell.git";

    fn root() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn manifest() -> serde_json::Value {
        let path = root().join("docs/adoption/release-manifest.json");
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn commit() -> String {
        "a".repeat(40)
    }

    fn package(name: &str, source: &str, version: Option<&str>) -> String {
        let manifest = manifest();
        let version = version.unwrap_or(manifest["release"].as_str().unwrap());
        format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n{source}\n")
    }

    fn pinned() -> String {
        format!("source = \"git+{URL}?rev={0}#{0}\"", commit())
    }

    fn check_pin(lock: &str, required: &[&str]) -> std::result::Result<String, String> {
        let required: Vec<_> = required.iter().map(|name| (*name).to_owned()).collect();
        let lock = format!("version = 4\n{lock}");
        check(&manifest(), &lock, URL, &commit(), &required).map_err(|error| error.to_string())
    }

    #[test]
    fn manifest_matches_workspace_release() {
        let read = |path: &str| -> toml::Table {
            fs::read_to_string(root().join(path))
                .unwrap()
                .parse()
                .unwrap()
        };
        let workspace = read("Cargo.toml")["workspace"].clone();
        let manifest = manifest();
        assert_eq!(
            manifest["release"].as_str(),
            workspace["package"]["version"].as_str()
        );
        let mut crates = Vec::new();
        for member in workspace["members"].as_array().unwrap() {
            let member = read(&format!("{}/Cargo.toml", member.as_str().unwrap()));
            let package = &member["package"];
            if package.get("publish").and_then(toml::Value::as_bool) != Some(false) {
                crates.push(package["name"].as_str().unwrap().to_owned());
            }
        }
        crates.sort();
        let mut listed: Vec<_> = manifest["crates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect();
        listed.sort();
        assert_eq!(listed, crates);
        let schemas = manifest["postgres_schema"].as_object().unwrap();
        assert_eq!(schemas.len(), 2);
        for kind in ["runtime", "service_extension"] {
            let path = schemas[kind].as_str().unwrap();
            assert!(root().join(path).is_file(), "missing definition: {path}");
        }
    }

    #[test]
    fn matching_git_pin_passes() {
        let lock =
            package("runtrell", &pinned(), None) + &package("runtrell-postgres", &pinned(), None);
        assert!(
            check_pin(&lock, &["runtrell"])
                .unwrap()
                .contains("Verified")
        );
    }

    #[test]
    fn every_crate_must_match_source_commit_and_version() {
        let commit = commit();
        for peer in [
            package("runtrell-postgres", "", None),
            package(
                "runtrell-postgres",
                "source = \"registry+https://index.crates.io/\"",
                None,
            ),
            package(
                "runtrell-postgres",
                &format!("source = \"git+{URL}#{}\"", "b".repeat(40)),
                None,
            ),
            package(
                "runtrell-postgres",
                &format!("source = \"git+{URL}/fork#{commit}\""),
                None,
            ),
            package("runtrell-postgres", &pinned(), Some("0.0.0")),
            package(
                "runtrell-postgres",
                &format!("source = \"git+{URL}?branch=main#{commit}\""),
                None,
            ),
            package(
                "runtrell-postgres",
                &format!("source = \"git+{URL}?rev={}#{commit}\"", "b".repeat(40)),
                None,
            ),
        ] {
            let lock = package("runtrell", &pinned(), None) + &peer;
            let error = check_pin(&lock, &["runtrell"]).unwrap_err();
            assert!(error.contains("runtrell-postgres"), "{error}");
        }
    }

    #[test]
    fn required_crate_must_exist_without_duplicates() {
        let single = package("runtrell", &pinned(), None);
        for (lock, required) in [
            (single.clone(), "runtrell-postgres"),
            (single.repeat(2), "runtrell"),
        ] {
            let error = check_pin(&lock, &[required]).unwrap_err();
            assert!(error.contains(required), "{error}");
        }
    }

    #[test]
    fn arguments_must_name_a_full_commit_a_bare_url_and_known_crates() {
        let lock = package("runtrell", &pinned(), None);
        let required = ["runtrell".to_owned()];
        let manifest = manifest();
        let commit = commit();
        assert!(check(&manifest, &lock, URL, "main", &required).is_err());
        assert!(check(&manifest, &lock, URL, &"A".repeat(40), &required).is_err());
        assert!(check(&manifest, &lock, &format!("git+{URL}"), &commit, &required).is_err());
        assert!(
            check(
                &manifest,
                &lock,
                &format!("{URL}?rev=a"),
                &commit,
                &required
            )
            .is_err()
        );
        assert!(check(&manifest, &lock, URL, &commit, &["other".to_owned()]).is_err());
        assert!(check(&manifest, &lock, URL, &commit, &[]).is_err());
    }
}
