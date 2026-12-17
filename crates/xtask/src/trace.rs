// SPDX-License-Identifier: Apache-2.0
use super::Requirement;
use std::collections::BTreeMap;

const EVIDENCE: &str = include_str!("trace-rc17.txt");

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
            if !matches!(status, "done" | "open" | "environment-bound")
                || (class == "host" && status == "done")
            {
                return Err(format!("invalid trace status for {id}: {status}").into());
            }
            evidence.insert(id, (class, status, source));
        }
    }
    if !expected.is_empty() {
        return Err(format!("missing trace evidence for {:?}", expected.keys()).into());
    }

    let mut out = String::from(
        r#"# Requirements trace

Baseline: Runtrell `v0.13.0-rc.17` (`baf49c9`).

The [requirements catalog](../requirements/catalog.json) and
[execution-service contract](execution-service.md#acceptance-tests) define the
acceptance criteria. The tables include baseline source evidence and follow-up
acceptance results on the rc.17 development branch.

- **done** — A named test, CI check or commit covers the requirement at its stated boundary.
- **open** — A specific acceptance test, combined scenario or result is missing.
- **environment-bound** — Acceptance requires privileged Linux, macOS, a live provider or a target deployment.

Entries that record a passing run identify the tested environment.
Consumer-side rows require evidence from the
adopting system. The release also requires a complete result set for the 31
agent evaluations, including failure classifications and zero inconclusive or
incomplete evaluations. That result set is open and sits outside the catalog,
execution-service and protocol row counts.

Regenerate with `cargo run -p xtask -- trace`.

"#,
    );
    let mut summary = String::from(
        "The [requirements trace](docs/design/requirements-trace.md) records the rc.17 baseline.\n\n\
         | Status | Catalog | Execution service |\n|---|---:|---:|\n",
    );
    for (group, group_status) in [
        ("Done", "done"),
        ("Environment-bound", "environment-bound"),
        ("Open", "open"),
        ("Consumer-side", ""),
    ] {
        out.push_str(&format!(
            "## {group}\n\n| ID | Scope | Status | rc.17 evidence or remaining acceptance |\n| --- | --- | --- | --- |\n",
        ));
        let mut catalog_count = 0;
        let mut execution_count = 0;
        evidence.retain(|id, (class, status, source)| {
            let row_group = if *class == "host" { "" } else { *status };
            if row_group != group_status {
                return true;
            }
            if *class == "service" {
                execution_count += 1;
            } else {
                catalog_count += 1;
            }
            out.push_str(&format!("| {id} | {class} | {status} | {source} |\n"));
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
