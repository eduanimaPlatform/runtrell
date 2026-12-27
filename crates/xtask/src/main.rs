// SPDX-License-Identifier: Apache-2.0
mod consumer_pin;
mod isolation;
#[cfg(test)]
mod model_tests;
mod round_trips;
mod trace;
use std::{collections::BTreeMap, fs, path::PathBuf};
struct Requirement {
    classification: String,
}
fn read_catalog(text: &str) -> Result<BTreeMap<String, Requirement>, Box<dyn std::error::Error>> {
    let catalog: serde_json::Value = serde_json::from_str(text)?;
    let mut rows = BTreeMap::new();
    for row in catalog.as_array().ok_or("catalog must be an array")? {
        let id = row["id"].as_str().ok_or("missing requirement id")?;
        let requirement = row["requirement"]
            .as_str()
            .ok_or("missing requirement text")?;
        let classification = row["classification"]
            .as_str()
            .ok_or("missing classification")?;
        if !matches!(classification, "core" | "optional" | "host") {
            return Err(format!("unknown classification: {classification}").into());
        }
        row["scope"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("missing classification scope")?;
        if requirement.trim().is_empty()
            || rows
                .insert(
                    id.to_owned(),
                    Requirement {
                        classification: classification.to_owned(),
                    },
                )
                .is_some()
        {
            return Err(format!("empty or duplicate requirement: {id}").into());
        }
    }
    let mut expected = Vec::new();
    for (prefix, count) in [
        ("RUN-", 8),
        ("TOOL-", 8),
        ("DATA-", 8),
        ("SBX-", 8),
        ("RES-", 7),
        ("PAR-", 6),
        ("REC-", 8),
        ("VAL-", 6),
        ("SEC-", 7),
        ("ARC-", 7),
        ("OPS-", 8),
        ("FORK-", 10),
        ("A", 28),
        ("F", 6),
        ("U", 9),
    ] {
        for number in 1..=count {
            expected.push(format!("{prefix}{number:02}"));
        }
    }
    expected.sort();
    if rows.keys().ne(expected.iter()) {
        return Err("catalog must contain exactly the 134 required IDs".into());
    }
    Ok(rows)
}

mod ambiguity;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    match std::env::args().nth(1).as_deref() {
        Some("ambiguity") => ambiguity::check(&root)?,
        Some("consumer-pin") => {
            consumer_pin::run(&root, &std::env::args().skip(2).collect::<Vec<_>>())?;
        }
        Some("postgres-round-trips") => {
            round_trips::run(&std::env::args().skip(2).collect::<Vec<_>>())?;
        }
        Some("models") => {
            let mode = std::env::args().nth(2).ok_or("expected models generate or models check")?;
            let today = std::process::Command::new("date").arg("+%F").output()?;
            if !today.status.success() {
                return Err("cannot determine current date".into());
            }
            let today = std::str::from_utf8(&today.stdout)?.trim();
            let (index, listing) = runtrell::models::generate(
                &fs::read_to_string(root.join("catalog/models.json"))?,
                &fs::read_to_string(root.join("catalog/models.schema.json"))?,
                today,
            )?;
            for (path, contents) in [
                ("crates/runtrell/src/models/index.json", index),
                ("catalog/README.md", listing),
            ] {
                let path = root.join(path);
                match mode.as_str() {
                    "generate" => fs::write(path, contents)?,
                    "check" if fs::read_to_string(&path)? == contents => {},
                    "check" => return Err(format!("stale generated model artifact {}", path.display()).into()),
                    _ => return Err("expected models generate or models check".into()),
                }
            }
        }
        Some("isolation-tests") | Some("isolation-results") => {
            let args: Vec<_> = std::env::args().collect();
            let suite = args.get(2).ok_or("missing suite")?;
            let feature = args.get(3).ok_or("missing feature")?;
            if args[1] == "isolation-tests" {
                for name in isolation::names(suite, feature)? {
                    println!("{name}");
                }
            } else {
                isolation::verify(
                    suite,
                    feature,
                    std::path::Path::new(args.get(4).ok_or("missing result directory")?),
                )?;
            }
        }
        Some("api-doc") => {
            let source = fs::read_to_string(root.join("crates/runtrell/src/api.rs"))?;
            let path = root.join("docs/design/api.md");
            let original = fs::read_to_string(&path)?;
            let mut out = original
                .split("<!-- generated-contracts -->")
                .next()
                .unwrap()
                .trim_end()
                .to_string();
            out.push_str("\n\n<!-- generated-contracts -->\n## Rust API contracts\n\nGenerated from the public Rust source by `cargo run -p xtask -- api-doc`. See [api.rs](../../crates/runtrell/src/api.rs) for the complete field, result, error, and enum definitions.\n\n```rust\n");
            for name in [
                "RunSpec",
                "ContinuationPolicy",
                "CompactionPolicy",
                "RunHandle",
                "ToolContext",
                "RecoveryProof",
                "PreparationContext",
                "PhysicalSendObservation",
                "PhysicalSendEvidence",
                "ToolDescriptor",
                "ModelRequest",
                "ModelReply",
                "Usage",
                "PriceEvidence",
                "SvgUsage",
                "SvgAuthorPrice",
                "ValidationReceipt",
                "Diagnostic",
                "JsonPosition",
            ] {
                let start = source
                    .find(&format!("pub struct {name} {{"))
                    .ok_or("missing public type")?;
                let tail = &source[start..];
                let end = tail.find("\n}").ok_or("unclosed type")? + 2;
                out.push_str(&tail[..end]);
                out.push_str("\n\n");
            }
            let start = source.find("pub trait Clock").ok_or("missing traits")?;
            let end = source
                .find("/// Content identity")
                .ok_or("missing trait boundary")?;
            out.push_str(&source[start..end]);
            out.push_str("```\n");
            fs::write(path, out)?;
        }
        Some("trace") => {
            let rows = read_catalog(&fs::read_to_string(
                root.join("docs/requirements/catalog.json"),
            )?)?;
            let (mut out, summary) = trace::render(&rows)?;
            let readme_path = root.join("README.md");
            let readme = fs::read_to_string(&readme_path)?;
            let (before, rest) = readme
                .split_once("<!-- requirement-summary -->")
                .ok_or("missing README summary start")?;
            let (_, after) = rest
                .split_once("<!-- /requirement-summary -->")
                .ok_or("missing README summary end")?;
            fs::write(
                readme_path,
                format!(
                    "{before}<!-- requirement-summary -->\n{summary}<!-- /requirement-summary -->{after}"
                ),
            )?;
            let path = root.join("docs/design/requirements-trace.md");
            // Keep independently maintained evidence beyond the generated table.
            if let Ok(previous) = fs::read_to_string(&path)
                && let Some((_, evidence)) = previous.split_once("<!-- supplemental-evidence -->")
            {
                out.push_str("\n<!-- supplemental-evidence -->");
                out.push_str(evidence);
            }
            fs::write(path, out)?;
        }
        Some("hashes") => {
            use sha2::{Digest, Sha256};
            // Adopted files evolve after the snapshot, so `extracted_sha256` is a
            // historical record of the initial extraction. Current checks cover the
            // provenance header, and, given the pinned Rig checkout, the source hash.
            const ORIGIN: &str =
                "Derived from Rig v0.45.0 (98ed06d7f1c911e6e4c7fdb5d690093bc964c514)";
            const COPYRIGHT: &str = "Copyright (c) 2024, Playgrounds Analytics Inc.";
            let rig = std::env::var_os("RIG_SNAPSHOT").map(std::path::PathBuf::from);
            let digest = |path: &std::path::Path| -> Result<String, Box<dyn std::error::Error>> {
                Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
            };
            let mut checked = 0;
            let mut sources = 0;
            let adopted: serde_json::Value = serde_json::from_str(&fs::read_to_string(
                root.join("docs/adoption/snapshot-files.json"),
            )?)?;
            for row in adopted.as_array().ok_or("manifest must be array")? {
                let target = row["target"].as_str().ok_or("missing target")?;
                let source = row["source"].as_str().ok_or("missing source")?;
                let head: String = fs::read_to_string(root.join(target))?
                    .lines()
                    .take(5)
                    .collect::<Vec<_>>()
                    .join("\n");
                if !head.contains(&format!("{ORIGIN}, {source}."))
                    || !head.contains(COPYRIGHT)
                    || !head.contains(
                        "inherited code: MIT (LICENSES/MIT-Rig.txt); changes: Apache-2.0.",
                    )
                {
                    return Err(format!("provenance header missing: {target}").into());
                }
                if let Some(rig) = &rig {
                    if Some(digest(&rig.join(source))?.as_str()) != row["source_sha256"].as_str() {
                        return Err(format!("Rig source hash mismatch: {source}").into());
                    }
                    sources += 1;
                }
                checked += 1;
            }
            let actual = format!(
                "{:x}",
                Sha256::digest(fs::read(root.join("LICENSES/MIT-Rig.txt"))?)
            );
            if actual != "42cf0f78132fe1de338cbff947bf5b9f7d2d8a377cb827c9df9e90b4b9499ef7" {
                return Err("MIT license hash mismatch".into());
            }
            println!(
                "Verified {checked} adopted-file provenance/license headers, {sources} Rig source hashes (set RIG_SNAPSHOT to check them), and the Rig MIT license; no manifests rewritten."
            );
        }
        _ => return Err("usage: cargo run -p xtask -- trace|hashes|api-doc|consumer-pin|postgres-round-trips|isolation-tests <linux|macos> <default|python>|isolation-results <suite> <feature> <directory>".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_rejects_missing_or_unknown_classification_and_empty_scope() {
        let valid = include_str!("../../../docs/requirements/catalog.json");
        let mut rows: serde_json::Value = serde_json::from_str(valid).unwrap();
        rows[0].as_object_mut().unwrap().remove("classification");
        assert!(read_catalog(&rows.to_string()).is_err());
        rows[0]["classification"] = "business".into();
        assert!(read_catalog(&rows.to_string()).is_err());
        rows[0]["classification"] = "core".into();
        rows[0]["scope"] = "".into();
        assert!(read_catalog(&rows.to_string()).is_err());
    }

    #[test]
    fn catalog_has_exactly_the_required_ids() {
        let rows = read_catalog(include_str!("../../../docs/requirements/catalog.json")).unwrap();
        assert_eq!(rows.len(), 134);
        let catalog: serde_json::Value =
            serde_json::from_str(include_str!("../../../docs/requirements/catalog.json")).unwrap();
        assert!(
            catalog
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["classification"].is_string())
        );
    }

    #[test]
    fn catalog_rejects_missing_unknown_duplicate_and_empty_requirements() {
        let valid = include_str!("../../../docs/requirements/catalog.json");
        let mut rows: serde_json::Value = serde_json::from_str(valid).unwrap();
        rows.as_array_mut().unwrap().pop();
        assert!(read_catalog(&rows.to_string()).is_err());
        assert!(read_catalog(&valid.replacen("A01", "A99", 1)).is_err());
        let mut rows: serde_json::Value = serde_json::from_str(valid).unwrap();
        let duplicate = rows[0].clone();
        rows.as_array_mut().unwrap().push(duplicate);
        assert!(read_catalog(&rows.to_string()).is_err());
        let mut rows: serde_json::Value = serde_json::from_str(valid).unwrap();
        rows[0]["requirement"] = serde_json::Value::String(String::new());
        assert!(read_catalog(&rows.to_string()).is_err());
    }
}
