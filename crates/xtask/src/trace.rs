// SPDX-License-Identifier: Apache-2.0
use super::Requirement;
use std::collections::BTreeMap;

const EVIDENCE: &str = include_str!("trace-rc6.txt");

pub(super) fn render(
    catalog: &BTreeMap<String, Requirement>,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let execution_ids = (1..=10).map(|n| format!("ES-{n:02}"));
    let mut expected: BTreeMap<_, _> = catalog
        .iter()
        .map(|(id, row)| (id.clone(), row.classification.as_str()))
        .chain(execution_ids.map(|id| (id, "service")))
        .collect();
    let mut evidence = BTreeMap::new();
    for line in EVIDENCE.lines().filter(|line| !line.is_empty()) {
        let [ids, status, source] = line.splitn(3, '|').collect::<Vec<_>>()[..] else {
            return Err(format!("invalid trace evidence: {line}").into());
        };
        if source.is_empty() {
            return Err(format!("missing trace evidence: {ids}").into());
        }
        for id in ids.split_ascii_whitespace() {
            let class = expected
                .remove(id)
                .ok_or_else(|| format!("unknown or duplicate trace ID: {id}"))?;
            if (class == "host") != (status == "Consumer-side") {
                return Err(format!("trace responsibility mismatch: {id}").into());
            }
            evidence.insert(id, (class, status, source));
        }
    }
    if !expected.is_empty() {
        return Err(format!("missing trace evidence for {:?}", expected.keys()).into());
    }

    let mut out = String::from(
        "# Requirements trace\n\n\
         Baseline: Runtrell `v0.13.0-rc.6` (`ec20c3d`).\n\n\
         Source criteria are in the [requirements catalog](../requirements/catalog.json) and\n\
         [execution-service contract](execution-service.md#acceptance-tests). Verified refers\n\
         to the named local contract or fixture boundary. Designed includes partial implementation\n\
         and lists the remaining acceptance condition. Linux status refers to privileged test\n\
         execution on this baseline. Consumer-side requires evidence from the adopting system.\n\n\
         Regenerate with `cargo run -p xtask -- trace`.\n\n",
    );
    let mut summary = String::from(
        "The [requirements trace](docs/design/requirements-trace.md) records the rc.6 baseline.\n\n\
         | Status | Catalog | Execution service |\n|---|---:|---:|\n",
    );
    for group in [
        "Verified",
        "Implemented, Linux execution pending",
        "Designed",
        "Not started",
        "Consumer-side",
    ] {
        out.push_str(&format!(
            "## {group}\n\n| ID | Scope | Evidence at rc.6 and remaining acceptance |\n|---|---|---|\n",
        ));
        let mut catalog_count = 0;
        let mut execution_count = 0;
        evidence.retain(|id, (class, status, source)| {
            if *status != group {
                return true;
            }
            if *class == "service" {
                execution_count += 1;
            } else {
                catalog_count += 1;
            }
            out.push_str(&format!("| {id} | {class} | {source} |\n"));
            false
        });
        out.push('\n');
        summary.push_str(&format!(
            "| {group} | {catalog_count} | {execution_count} |\n"
        ));
    }
    if !evidence.is_empty() {
        return Err(format!("unknown trace status for {:?}", evidence.keys()).into());
    }
    Ok((out, summary))
}
