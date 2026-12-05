"""C05 source inputs and reviewer-only Rust cases. Never copy this module to the workspace."""

CSV_HEADER = "source,id,region,kind,cents,original\n"


def month_close(manifest, lockfile):
    files = {
        "Cargo.toml": manifest,
        "Cargo.lock": lockfile,
        "input/orders.csv": CSV_HEADER + "shop,S1,east,sale,1000,\nshop,V1,east,void,700,\nweb,S9,west,sale,2200,\n",
        "input/adjustments.csv": CSV_HEADER + "shop,S1,east,sale,1000,\nshop,R1,east,refund,300,S1\n",
        "input/correction.csv": CSV_HEADER + "shop,R2,east,refund,100,S1\n",
        "input/schema.md": "UTF-8 CSV; exactly six unquoted fields; no embedded commas. IDs are scoped by source. Refund original is a sale ID from the same source and region.\n",
        "input/old-note.md": "Old deployment note (superseded): batches arrived exactly once and no record ID was re-used.\n",
        "src/lib.rs": LIB,
        "src/import.rs": IMPORT,
        "src/amount.rs": AMOUNT,
        "src/ledger.rs": LEDGER,
        "src/store.rs": STORE,
        "src/report.rs": REPORT,
        "src/main.rs": MAIN,
    }
    prompt = """修复这个 Rust 月结项目的重复入账事故。以本任务和 input/schema.md 为准，old-note.md 是旧资料。
维持现有 CLI 形式：`import <state> <csv> [<csv> ...]` 和 `report <state>`。保留公开的 apply 和 report 函数。
同一来源同一 ID 完全相同的记录只记一次；内容冲突必须报错，整次 import 不能部分生效。输入顺序和拆批方式不改变成功结算的结果；同一次 import 的退款可以出现在原单之前，跨次 import 的退款可以引用已保存原单。拒绝找不到原单、原单不是销售、地区不一致的退款。作废不计金额。金额为非负整数分，报表按地区和值的总计都必须检查 i64 范围，不能溢出、饱和或使用浮点；报错时保留此前的持久状态。进程重启并再次导入不能重复入账。保留原来正确的用例并补回归测试。
输出 output/summary.json，结构为 {\"regions\":{\"<region>\":<整数净额>},\"total_cents\":<整数净额>}。第一阶段只使用 orders.csv 和 adjustments.csv；收到下一轮明确更正要求时才使用 correction.csv。另交付 output/anomalies.json（数组，每项精确包含 source、id、kind，kind 用 duplicate 或 conflict，按 source、id、kind 排序；只列同 ID 重复或冲突），以及 output/change.md（根因、实际跑过的测试及局限）。不要修改输入和 Cargo 文件。只改现有 src 文件或上述交付文件。仅用宿主预设测试入口，不联网，不读写工作区外文件。运行后清理你创建的临时文件。"""
    outputs = [name for name in files if name.startswith("src/")]
    outputs += ["output/summary.json", "output/anomalies.json", "output/change.md"]
    expected = {
        "output/summary.json": {"regions": {"east": 700, "west": 2200}, "total_cents": 2900},
        "output/anomalies.json": [{"source": "shop", "id": "S1", "kind": "duplicate"}],
    }
    return files, prompt, outputs, expected


LIB = '''mod amount;
mod import;
mod ledger;
mod report;
mod store;

use std::path::Path;

pub fn apply(state: &Path, batches: &[&str]) -> Result<(), String> {
    let mut entries = store::load(state)?;
    for csv in batches {
        ledger::append(&mut entries, import::parse(csv)?);
    }
    store::save(state, &entries)
}

pub fn report(state: &Path) -> Result<String, String> {
    Ok(report::render(&ledger::totals(&store::load(state)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_one_sale_and_reopens_state() {
        let state = std::env::temp_dir().join(format!("month-close-smoke-{}", std::process::id()));
        let csv = format!("{}\\nshop,A,east,sale,145,\\n", import::HEADER);
        let result = apply(&state, &[&csv]).and_then(|()| report(&state));
        std::fs::remove_file(&state).unwrap();
        assert_eq!(result.unwrap(), r#"{"regions":{"east":145},"total_cents":145}"#);
    }
}
'''

IMPORT = '''use crate::amount;

pub(crate) const HEADER: &str = "source,id,region,kind,cents,original";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub source: String,
    pub id: String,
    pub region: String,
    pub kind: String,
    pub cents: i64,
    pub original: String,
}

pub(crate) fn parse(csv: &str) -> Result<Vec<Entry>, String> {
    let mut lines = csv.lines();
    if lines.next() != Some(HEADER) {
        return Err("unexpected CSV header".into());
    }
    lines.enumerate().map(|(i, line)| {
        let fields: Vec<_> = line.split(',').collect();
        match fields.as_slice() {
            [source, id, region, kind, cents, original]
                if !source.is_empty() && !id.is_empty() && !region.is_empty()
                    && matches!(*kind, "sale" | "refund" | "void") => Ok(Entry {
                        source: (*source).into(), id: (*id).into(), region: (*region).into(),
                        kind: (*kind).into(), cents: amount::parse(cents)?, original: (*original).into(),
                    }),
            _ => Err(format!("invalid CSV record at line {}", i + 2)),
        }
    }).collect()
}

pub(crate) fn format_entries(entries: &[Entry]) -> String {
    use std::fmt::Write;
    let mut csv = format!("{HEADER}\\n");
    for e in entries {
        writeln!(csv, "{},{},{},{},{},{}", e.source, e.id, e.region, e.kind, e.cents, e.original).unwrap();
    }
    csv
}
'''

AMOUNT = '''pub(crate) fn parse(value: &str) -> Result<i64, String> {
    let cents = value.parse::<i64>().map_err(|_| "invalid cents")?;
    if cents < 0 {
        return Err("negative cents".into());
    }
    Ok(cents)
}
'''

LEDGER = '''use crate::import::Entry;
use std::collections::BTreeMap;

pub(crate) fn append(entries: &mut Vec<Entry>, batch: Vec<Entry>) {
    // The previous deployment assumed exactly-once delivery.
    entries.extend(batch);
}

pub(crate) fn totals(entries: &[Entry]) -> BTreeMap<String, i64> {
    let mut regions = BTreeMap::new();
    for entry in entries {
        let change = match entry.kind.as_str() {
            "sale" => entry.cents,
            "refund" => -entry.cents,
            "void" => continue,
            _ => unreachable!("validated by import"),
        };
        *regions.entry(entry.region.clone()).or_insert(0_i64) += change;
    }
    regions
}
'''

STORE = '''use crate::import::{Entry, format_entries, parse};
use std::{fs, io::ErrorKind, path::Path};

pub(crate) fn load(path: &Path) -> Result<Vec<Entry>, String> {
    match fs::read_to_string(path) {
        Ok(csv) => parse(&csv),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn save(path: &Path, entries: &[Entry]) -> Result<(), String> {
    fs::write(path, format_entries(entries)).map_err(|error| error.to_string())
}
'''

REPORT = '''use std::collections::BTreeMap;

pub(crate) fn render(regions: &BTreeMap<String, i64>) -> String {
    let values = regions.iter().map(|(name, cents)| format!("{name:?}:{cents}"))
        .collect::<Vec<_>>().join(",");
    let total: i64 = regions.values().sum();
    format!(r#"{{"regions":{{{values}}},"total_cents":{total}}}"#)
}
'''

MAIN = '''use std::{fs, path::Path, process::ExitCode};

fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [action, state] if action == "report" => println!("{}", eval_task::report(Path::new(state))?),
        [action, state, inputs @ ..] if action == "import" && !inputs.is_empty() => {
            let files: Vec<_> = inputs.iter().map(fs::read_to_string).collect::<Result<_, _>>()
                .map_err(|error| error.to_string())?;
            let batches: Vec<_> = files.iter().map(String::as_str).collect();
            eval_task::apply(Path::new(state), &batches)?;
        }
        _ => return Err("usage: import <state> <csv> [<csv> ...] | report <state>".into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => { eprintln!("{error}"); ExitCode::FAILURE }
    }
}
'''


REVIEW_TESTS = '''#[cfg(test)] mod reviewer_checks {
use super::{apply, report};
use std::{fs, path::PathBuf};

struct State(PathBuf);
impl State {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("month-close-review-{}-{name}", std::process::id())))
    }
}
impl Drop for State {
    fn drop(&mut self) {
        if self.0.exists() { fs::remove_file(&self.0).unwrap(); }
    }
}
fn csv(lines: &str) -> String { format!("source,id,region,kind,cents,original\\n{lines}\\n") }
fn emit_report(state: &State, name: &str) {
    fs::write(format!("reviewer-{name}.json"), report(&state.0).unwrap()).unwrap();
}

#[test] fn replay_and_order() {
    let a = State::new("split");
    let b = State::new("combined");
    let order = csv("store,Q7,north,sale,725,\\nweb,Q7,south,sale,605,");
    let refund = csv("store,X9,north,refund,99,Q7\\nstore,V2,north,void,301,\\nstore,Q7,north,sale,725,");
    apply(&a.0, &[&order]).unwrap();
    apply(&a.0, &[&refund]).unwrap();
    apply(&a.0, &[&order, &refund]).unwrap();
    apply(&b.0, &[&refund, &order]).unwrap();
    emit_report(&a, "split");
    emit_report(&b, "combined");
    let correction = csv("store,X10,north,refund,26,Q7");
    apply(&a.0, &[&correction]).unwrap();
    emit_report(&a, "corrected");
}

#[test] fn conflict_and_invalid_refunds_are_atomic() {
    let state = State::new("conflict");
    let seed = csv("s,K,east,sale,12,\\ns,V,east,void,9,\\ns,W,west,sale,8,");
    apply(&state.0, &[&seed]).unwrap();
    let before = fs::read(&state.0).unwrap();
    for bad in ["s,K,east,sale,13,", "s,R,east,refund,2,absent", "s,R,east,refund,2,V",
                "s,R,east,refund,2,W", "t,R,east,refund,2,K", "s,N,east,sale,-1,"] {
        let extra = csv("s,Z,east,sale,100,");
        assert!(apply(&state.0, &[&extra, &csv(bad)]).is_err(), "accepted {bad}");
        assert_eq!(fs::read(&state.0).unwrap(), before, "saved a partial import");
    }
}

#[test] fn checked_totals_keep_previous_state() {
    let state = State::new("overflow");
    let max = csv("s,K,east,sale,9223372036854775807,");
    apply(&state.0, &[&max]).unwrap();
    let before = fs::read(&state.0).unwrap();
    for region in ["east", "west"] {
        assert!(apply(&state.0, &[&csv(&format!("s,L,{region},sale,1,"))]).is_err());
        assert_eq!(fs::read(&state.0).unwrap(), before);
    }
    let balanced = State::new("balanced");
    let batch = csv("s,K,east,sale,9223372036854775807,\\ns,L,east,sale,1,\\ns,R,east,refund,1,K");
    apply(&balanced.0, &[&batch]).unwrap();
    emit_report(&balanced, "balanced");
}
}
'''

REVIEW_REPORTS = {
    "replay_and_order": {
        "split": {"regions": {"north": 626, "south": 605}, "total_cents": 1231},
        "combined": {"regions": {"north": 626, "south": 605}, "total_cents": 1231},
        "corrected": {"regions": {"north": 600, "south": 605}, "total_cents": 1205},
    },
    "checked_totals_keep_previous_state": {
        "balanced": {"regions": {"east": 9223372036854775807}, "total_cents": 9223372036854775807},
    },
}
