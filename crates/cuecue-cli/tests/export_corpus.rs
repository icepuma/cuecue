//! Differential test of `cuecue export --out json` against the conformance corpus, whose
//! `expect/*` sections are `cue export --out json` stdout/stderr recorded once by
//! `scripts/oracle.sh`. Unlike the conformance crate's test (which compares JSON values through
//! the embedding API), this compares the CLI's bytes: exact stdout for exports, and failure plus
//! exact stderr for errors; plus `--out yaml` against `tests/export-yaml.oracle` (recorded by
//! `tests/oracle-yaml.sh`) or Go CUE for cases without a stored result.
//! Ratcheted in `tests/export-baseline.txt` (`ID` = stdout/exit match,
//! `ID msg` = stderr matches too, `ID yaml` = YAML output matches); `CUECUE_BLESS=1` rewrites it.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cuecue_conformance::{Case, Expect, corpus_dir, load_corpus, parse_txtar};

mod timeout;

/// What one case earned: its baseline keys, and a `=== id kind` block with the expected and
/// actual output for each key it missed.
#[derive(Default)]
struct Earned {
    keys: Vec<String>,
    failures: String,
    preview_match: bool,
}

impl Earned {
    fn miss(&mut self, id: &str, kind: &str, want: &str, got: &str) {
        let _ = write!(
            self.failures,
            "=== {id} {kind}\n--- want\n{want}\n--- got\n{got}\n"
        );
    }
}

/// Runs one case.
fn run(bin: &Path, case: &Case, raw: &str, yaml: Option<&String>, tmp: &Path) -> Earned {
    let work = tmp.join(case.id.replace('/', "_"));
    let _ = fs::remove_dir_all(&work);
    for (p, body) in &case.files {
        let f = work.join(p);
        if let Some(d) = f.parent() {
            fs::create_dir_all(d).expect("create fixture directory");
        }
        fs::write(&f, body).expect("write fixture");
    }
    fs::create_dir_all(&work).expect("create fixture directory");
    let export = |bin: &Path, fmt: &str, experiment: &str| {
        timeout::output(
            Command::new(bin)
                .args(["export", "--out", fmt])
                .args(&case.args)
                .env("CUE_EXPERIMENT", experiment)
                .current_dir(&work)
                .stdin(std::process::Stdio::null())
                .env("CUE_REGISTRY", "none")
                .env("CUE_CACHE_DIR", work.join(".cache")),
            None,
        )
    };
    let out = export(bin, "json", "");
    let mut e = Earned::default();
    // Private fixtures, error cases and output that cannot be stored in
    // txtar are checked against the pinned Go binary in the same directory.
    let want = yaml.map_or_else(
        || export(Path::new("cue"), "yaml", "").expect("run cue export --out yaml"),
        |text| std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: text.as_bytes().to_vec(),
            stderr: Vec::new(),
        },
    );
    let got = export(bin, "yaml", "");
    if want.status.code().is_some() && got.as_ref() == Ok(&want) {
        e.keys.push(format!("{} yaml", case.id));
    } else {
        e.miss(&case.id, "yaml", &format!("{want:?}"), &format!("{got:?}"));
    }
    let want = export(Path::new("cue"), "yaml", "yamlgoccy").expect("run preview YAML export");
    let got = export(bin, "yaml", "yamlgoccy");
    e.preview_match = want.status.code().is_some() && got.as_ref() == Ok(&want);
    if !e.preview_match {
        e.miss(
            &case.id,
            "preview-yaml",
            &format!("{want:?}"),
            &format!("{got:?}"),
        );
    }
    let _ = fs::remove_dir_all(&work);
    let out = match out {
        Ok(o) => o,
        Err(err) => {
            e.miss(&case.id, "exit", "", &format!("({err})"));
            return e;
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let (_, sections) = parse_txtar(raw);
    let want = |name: &str| {
        sections
            .iter()
            .find(|(n, _)| n == name)
            .map_or_else(String::new, |(_, b)| b.clone())
    };
    match &case.expect {
        Expect::Export(_) if out.status.success() && stdout == want("expect/export.json") => {
            e.keys.push(case.id.clone());
        }
        Expect::Export(_) => {
            let got = if out.status.success() {
                stdout.into_owned()
            } else {
                format!("(failed)\n{stderr}")
            };
            e.miss(&case.id, "exit", &want("expect/export.json"), &got);
        }
        Expect::Error(_) if out.status.code() == Some(1) => {
            // `cue` prints the real path (macOS temp dirs live under /private).
            let w = fs::canonicalize(tmp)
                .unwrap_or_else(|_| tmp.to_path_buf())
                .join(work.file_name().unwrap_or_default());
            let w = w.display().to_string();
            let got = stderr.replace(&format!("{w}/"), "").replace(&w, ".");
            e.keys.push(case.id.clone());
            let w = want("expect/error");
            if got.trim_end() == w.trim_end() {
                e.keys.push(format!("{} msg", case.id));
            } else {
                e.miss(&case.id, "msg", w.trim_end(), got.trim_end());
            }
        }
        Expect::Error(_) => {
            let w = want("expect/error");
            e.miss(&case.id, "exit", &format!("(failed)\n{w}"), &stdout);
        }
    }
    e
}

#[test]
fn data_errors_keep_their_source_positions() -> Result<(), String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cuecue-encoding/tests/data/decode");
    for name in [
        "bom_in_stream.jsonl",
        "t_bad_date.toml",
        "t_bad_time.toml",
        "t_datetime_bad_offset.toml",
        "t_datetime_space_local.toml",
    ] {
        let expected =
            fs::read_to_string(dir.join(format!("{name}.out"))).map_err(|e| e.to_string())?;
        let output = Command::new(env!("CARGO_BIN_EXE_cuecue"))
            .args(["export", name])
            .current_dir(&dir)
            .output()
            .map_err(|e| e.to_string())?;
        assert_eq!(output.status.code(), Some(1), "{name}");
        assert_eq!(
            format!("exit 1\n{}", String::from_utf8_lossy(&output.stderr)),
            expected,
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn export_corpus() -> Result<(), String> {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cuecue"));
    let dir = corpus_dir();
    let cases = load_corpus(&dir)?;
    let oracle =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/export-yaml.oracle"))
            .map_err(|e| e.to_string())?;
    let yaml: HashMap<String, String> = parse_txtar(&oracle).1.into_iter().collect();
    let tmp = std::env::temp_dir().join(format!("cuecue-export-{}", std::process::id()));
    let earned: Vec<Earned> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..4)
            .map(|i| {
                let (bin, dir, tmp, cases, yaml) = (&bin, &dir, &tmp, &cases, &yaml);
                sc.spawn(move || {
                    let mut out = Vec::new();
                    for c in cases.iter().skip(i).step_by(4) {
                        let raw =
                            fs::read_to_string(dir.join("cases").join(format!("{}.txtar", c.id)))
                                .expect("read corpus input");
                        out.push(run(bin, c, &raw, yaml.get(&c.id), tmp));
                    }
                    out
                })
            })
            .collect();
        hs.into_iter()
            .flat_map(|h| h.join().expect("export worker panicked"))
            .collect::<Vec<Earned>>()
    });
    // `CUECUE_EXPORT_FAILURES=path`: every missed key's expected and actual output (for
    // `scripts/parity-report.sh`).
    if let Some(path) = std::env::var_os("CUECUE_EXPORT_FAILURES") {
        let text: String = earned.iter().map(|e| e.failures.as_str()).collect();
        fs::write(path, text).map_err(|e| e.to_string())?;
    }
    let _ = fs::remove_dir_all(&tmp);
    let failure = earned
        .iter()
        .find(|e| !e.failures.is_empty())
        .map(|e| e.failures.clone());
    let preview = earned.iter().filter(|e| e.preview_match).count();
    println!("preview YAML export: {preview}/{} exact", earned.len());
    let earned: BTreeSet<String> = earned.into_iter().flat_map(|e| e.keys).collect();
    let count = |suffix: &str| earned.iter().filter(|k| k.ends_with(suffix)).count();
    let (msg, yaml_pass) = (count(" msg"), count(" yaml"));
    let pass = earned.len() - msg - yaml_pass;
    let errors = cases
        .iter()
        .filter(|c| matches!(c.expect, Expect::Error(_)))
        .count();
    println!(
        "export corpus: {pass}/{} exact (stdout or failure), {msg}/{errors} error messages exact, \
         {yaml_pass}/{} --out yaml exact",
        cases.len(),
        cases.len()
    );
    if let Some(detail) = failure {
        return Err(detail);
    }
    let baseline_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/export-baseline.txt");
    let regressed: Vec<String> = fs::read_to_string(&baseline_path)
        .map_err(|e| e.to_string())?
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter(|l| !earned.contains(*l))
        .map(str::to_owned)
        .collect();
    if regressed.is_empty() && std::env::var_os("CUECUE_BLESS").is_some_and(|v| v == "1") {
        let mut t = String::from("# `cuecue export` exact matches. Rewrite with CUECUE_BLESS=1.\n");
        for k in &earned {
            t.push_str(k);
            t.push('\n');
        }
        return fs::write(&baseline_path, t).map_err(|e| e.to_string());
    }
    for r in &regressed {
        println!("REGRESSED {r}");
    }
    if regressed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} export cases regressed", regressed.len()))
    }
}

#[test]
fn import_preserves_toml_time_constraints() -> Result<(), String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cuecue-encoding/tests/data/decode");
    let output = Command::new(env!("CARGO_BIN_EXE_cuecue"))
        .args(["import", "-o", "-", "t_datetimes.toml"])
        .current_dir(dir)
        .output()
        .map_err(|e| e.to_string())?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        r#"
odt1: "1979-05-27T07:32:00Z" & time.Format(time.RFC3339)
odt2: "1979-05-27T00:32:00-07:00" & time.Format(time.RFC3339)
odt3: "1979-05-27T00:32:00.999999-07:00" & time.Format(time.RFC3339)
ldt1: "1979-05-27T07:32:00" & time.Format("2006-01-02T15:04:05")
ldt2: "1979-05-27T00:32:00.999999" & time.Format("2006-01-02T15:04:05")
ld1:  "1979-05-27" & time.Format(time.RFC3339Date)
lt1:  "07:32:00" & time.Format("15:04:05")
lt2:  "00:32:00.999999" & time.Format("15:04:05")
"#
        .trim_start()
    );
    Ok(())
}

#[test]
fn slice_errors_retain_operand_positions() -> Result<(), String> {
    for (source, expected) in [
        (
            "i: 1.0, a:[1][:i]",
            "a: cannot use 1.0 (type float) as type int in slice index:\n    -:1:11\n    -:1:4\n",
        ),
        (
            "a:[1][:(1|2)]",
            "a: unresolved disjunction 1 | 2 (type int):\n    -:1:3\n",
        ),
        (
            "a: ([1]|[2])[:]",
            "a: non-concrete slice subject ([1]|[2]):\n    -:1:4\n    -:1:5\na: unresolved disjunction [1] | [2] (type list):\n    -:1:4\n",
        ),
        (
            "a: [1][:(*1.0|2)]",
            "a: cannot use 1.0 (type float) as type int in slice index:\n    -:1:4\n    -:1:11\n",
        ),
    ] {
        let out = timeout::output(
            Command::new(env!("CARGO_BIN_EXE_cuecue")).args(["export", "-"]),
            Some(source),
        )?;
        assert!(!out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stderr), expected, "{source}");
    }
    Ok(())
}

#[test]
fn selected_value_supplies_missing_error_path() -> Result<(), String> {
    for args in [vec!["eval", "-c"], vec!["def"], vec!["export"]] {
        let out = timeout::output(
            Command::new(env!("CARGO_BIN_EXE_cuecue"))
                .args(&args)
                .args(["-e", "a", "-"]),
            Some("a:{b:_|_}"),
        )?;
        assert!(!out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "a: explicit error (_|_ literal) in source:\n    -:1:6\n",
            "{args:?}"
        );
    }
    Ok(())
}

fn export_stats(source: &str) -> Result<serde_json::Value, String> {
    command_stats(&["export"], source)
}

fn command_stats(args: &[&str], source: &str) -> Result<serde_json::Value, String> {
    let output = timeout::output(
        Command::new(env!("CARGO_BIN_EXE_cuecue"))
            .args(args)
            .arg("-")
            .env("CUE_STATS_FILE", "-"),
        Some(source),
    )?;
    assert!(
        output.status.success(),
        "{source}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stderr).map_err(|e| e.to_string())
}

#[test]
fn references_during_disjunctions() -> Result<(), String> {
    // A reference can start a disjunction or read an existing choice.
    // Order affects both cycle diagnostics and the lifetime of the alternatives.
    let cases: &[&[&str]] = &[
        &[
            "t:{a:0,out:1}|{a:[_],out:(t & {a:a[0]}).out}|{a:[_],out:(t & {a:a[0]}).out}",
            "out:(t & {a:0}).out",
        ],
        &["a:(b & 8)|*(d & 9)", "b:c+2", "c:6 & a-2", "d:b+2"],
        &["a:*(b+1)|c+5", "b:c+2", "c:a-3", "c:8"],
        &[
            "a:*(b & 8)|(d & 9)",
            "b:c+2",
            "c:*(6 & (a-2)) | (d & 9)",
            "d:b+2",
        ],
        &["b:a.b", "a:*{b:1}|{b:2}"],
        &["x:1|*{b:y}", "let z=x", "y:z & 1"],
        &["let z=x", "x:1|*{b:y}", "y:z & 1"],
        &["let z=x", "y:z & 1", "x:1|*{b:y}"],
        &["let z=x", "x:1", "y:z+1"],
        &["x:1", "let z=x", "y:z"],
        &["x:{v:1|*{b:y}}", "y:x.v & 1"],
        &["x:1|*{b:y}", "y:or([for v in [x] {v}]) & 1"],
        &["x:1|*{b:y}", "y:x & 1"],
        &["y:z+1", "let z=1"],
        &["y:z.a", "let z={a:1}"],
        &["d:e-1", "e:1+d", "e:*2|0"],
    ];
    for declarations in cases {
        compare_export_stats(&declarations.join(", "))?;
        let mut reversed = declarations.to_vec();
        reversed.reverse();
        compare_export_stats(&reversed.join(", "))?;
    }
    Ok(())
}

#[test]
fn suspended_operand_reads() -> Result<(), String> {
    // Each read can start a different task before z supplies a value.
    for rhs in [
        "x-1",
        "x-1,y:int",
        "x-1,y:>=0",
        "x-1+len([])",
        "(x-1)+0",
        "x-1,y:3",
        "x-1,y:4",
        "x-1,y:number",
        "x-1,y:_",
        "x-1,y:<5",
    ] {
        for n in [1, 2, 4] {
            let reads = "x:y+1,".repeat(n);
            compare_export_stats(&format!("{reads}x:z+1,z:3,y:{rhs}"))?;
        }
    }
    for n in 1..=5 {
        let reads = "x:y+1,".repeat(n);
        compare_export_stats(&format!("{reads}x:z+1,z:3,y:x-1,y:#Y,#Y:bool|int"))?;
    }
    // Finishing an inline expression can wake an earlier operand.
    for term in [
        "len([])",
        "len({})",
        "len([0])-1",
        "len({a:1})-1",
        "len(\"\")",
        "(0 & int)",
        "(0|*0)",
        "0",
        "[0][0]",
        "{v:0}.v",
        "int & 0",
        "len([for i in [] {i}])",
    ] {
        compare_export_stats(&format!("x:y+1,x:y+1,x:z+1,z:3,y:x-1+({term})"))?;
    }
    // A reader outside the cycle sees the error at the cycle entry.
    for entry in 0..=4 {
        for last in entry..=entry + 3 {
            let mut fields = (0..last)
                .map(|i| format!("v{i}:v{}+1", i + 1))
                .collect::<Vec<_>>();
            fields.push(format!("v{last}:v{entry}+1"));
            compare_export_stats(&fields.join(","))?;
        }
    }
    // A cycle without a value must report each waiting field.
    for source in [
        "a:b+1,b:c+1,c:a-2,a:z+1,z:3",
        "a:b+1,b:c+1,c:a-2,b:z+1,z:3",
        "a:b+1,b:c+1,c:a-2,c:z+1,z:3",
        "a:b+1,b:c+1,c:a-2,a:4",
        "a:b+1,b:c+1,c:a-2,b:4",
        "a:b+1,b:c+1,c:a-2,c:4",
        "a:b+1,b:c+1,c:a-2",
        "a:b+1,b:a-1,a:z+1,z:3",
        "a:b+1,b:a-1,a:z+1,z:3,b:int",
        "a:b+1,b:a-1,a:z+1,z:3,b:>5",
        "a:b+1,b:a-1,a:z+1,z:3,b:3",
        "a:b+1,b:a+1,a:z+1,z:3",
        "a:b+1,b:a-1,b:2,a:4",
        "x:y+1,y:x-1,x:4,y:3",
        "a:b+1,b:a-1,a:2,a:3",
        "v0:v1+1,v1:v0-1",
        "v0:v1+1,v1:v2+1,v2:v0-2",
        "v0:v1+1,v1:v2+1,v2:v3+1,v3:v0-3",
        "v0:v1+1,v1:v2+1,v2:v3+1,v3:v4+1,v4:v0-4",
        "v0:v1+1,v1:v2+1,v2:v3+1,v3:v4+1,v4:v5+1,v5:v0-5",
        "v0:v1+1,v1:v2+1,v2:v3+1,v3:v4+1,v4:v5+1,v5:v6+1,v6:v0-6",
    ] {
        compare_export_stats(source)?;
    }
    Ok(())
}

#[test]
fn comprehension_dependencies() -> Result<(), String> {
    // A guard may read through an alias, select a default, or wait
    // for a sibling to promote an optional field. Check the counters
    // as well as output so a second evaluation cannot hide a stale read.
    for source in [
        "x: *false|bool\ng: x\nif g {a:1}\nif true {x:true}",
        "items: {}\nn: len(items)\nif n > 0 {ok: true}\nif true {items: a:1}",
        "x: *false|bool\nif x {a:1}\nif true {x:true}",
        "x: *false|bool\nif true {x:true}\nif x {a:1}",
        "x:*false|bool,g:x,h:g,if h {a:1},if true {x:true}",
        "x:*false|bool,g:!x,if g {a:1},if true {x:true}",
        "x:*1|int,g:x+1,if g>2 {a:1},if true {x:2}",
        "x:{v:*false|bool},if x.v {a:1},if true {x:v:true}",
        "x:{v:*false|bool},g:x.v,if g {a:1},if true {x:v:true}",
        "x: {},if len(x)>0 {a:1},if true {x:v:true}",
        "x: {},if x.v!=_|_ {a:1},if true {x:v:true}",
        "x: {},for k,v in x {out:(k):v},if true {x:v:true}",
        "x:{v:1},if x.v==1 {a:1},if true {x:z:true}",
        "x:{v:1},if x.v==1 {a:1},if false {x:v:true}",
        "x:*false|bool,g:x,if g {a:1},if false {x:true}",
        "x:*false|bool,if x {a:1},if true {x:true},if true {x:bool}",
        "x:*false|bool,if x {a:1},if y {x:true},if true {y:true}",
        "x:*false|bool,if x {a:1}, if true {if true {x:true}}",
        "t:{if t.b == _|_ {a:1},if t.a == _|_ {b:1}}",
        "x:{raises?:{},if raises==_|_ {ret:a:1},ret?:{},if ret!=_|_ {raises:a:1}}",
        "x:{ret?:{},if ret!=_|_ {raises:a:1},raises?:{},if raises==_|_ {ret:a:1}}",
        "x:{raises?:{},if raises==_|_ {ret:a:1},ret?:{},if ret!=_|_ {foo:a:1}}",
        "x:{ret?:{},if ret!=_|_ {foo:a:1},raises?:{},if raises==_|_ {ret:a:1}}",
        "x:{if #E.x!=_|_ {#E:y:true},if #E.y==_|_ {#E:x:true},#E:[_]:bool}",
        "x:{if #E.x!=_|_ {#E:y:true},if #E.y==_|_ {#E:x:true},#E:[_]:bool,#E:x:true}",
        "x:{if #E.x==_|_ {#E:y:true},if #E.y==_|_ {#E:x:true},#E:[_]:bool}",
        "a:{flag:bool|*false,items:[string]:string,results:[string]:int},a:flag:true,if a.flag {a: items: i:\"d\"},for k,v in a.items {a:results:(k):2}",
        "a:{flag:bool|*false,items:[string]:string,results:[string]:int},a:flag:true,for k,v in a.items {a:results:(k):2},if a.flag {a:items:i:\"d\"}",
        "a:{flag:bool|*false,items:{i:1}},a:flag:true,for k,v in a.items {a:results:(k):2}",
        "a:{flag:bool|*false,items:{}},a:flag:true,if a.flag {a:items:i:1}",
        "a:{flag:bool|*false,items:{}},a:flag:true,if a.flag {a:items:i:1},for k,v in a.items {a:results:(k):2}",
        "a:{flag:bool|*false,items:{}},a:flag:true,if a.flag {a:items:i:1},for k,v in a.items {out:(k):2}",
        "a:{items:{i:1}},for k,v in a.items {a:results:(k):2}",
        "a:{flag:bool|*false},a:flag:true,if a.flag {b:1}",
        "a:{items:{i:1}},for k,v in a.items {out:(k):2}",
        "a:{flag:bool|*false,items:{i:1}},a:flag:true,for k,v in a.items {out:(k):2}",
    ] {
        compare_export_stats(source)?;
    }
    for producer in [
        "if true {if true {c:g:1}}",
        "for i in [1] {if i == 1 {c:g:i}}",
        "if true {c:g:1}",
        "if true {c:{if true {g:1}}}",
    ] {
        for guard in ["if c.g != _|_ {seen:c.g}", "if c.g == _|_ {seen:0}"] {
            compare_export_stats(&format!("x:{{c:{{}},{guard},{producer}}}"))?;
            compare_export_stats(&format!("x:{{c:{{}},{producer},{guard}}}"))?;
        }
    }
    // A field-set read waits for dynamic labels. A comparison with
    // bottom can finalize the field before the dynamic label arrives.
    for (prefix, producer) in [
        ("", r#"if true {("c"):g:1}"#),
        ("", r#"if true {if true {("c"):g:1}}"#),
        (r#"key:"c","#, "if true {(key):g:1}"),
    ] {
        for guard in ["if len(c)>0 {seen:1}", "if c != _|_ {if c.g==1 {seen:1}}"] {
            compare_export_stats(&format!("{prefix}x:{{c:{{}},{guard},{producer}}}"))?;
            compare_export_stats(&format!("{prefix}x:{{c:{{}},{producer},{guard}}}"))?;
        }
    }
    Ok(())
}

#[test]
fn nested_embedding_updates() -> Result<(), String> {
    // The label may already exist when a later task contributes a field.
    // Keep the receiver subscribed through dynamic keys, list indices,
    // a shared parent, and a disjunction that rejects one alternative.
    for source in [
        "x:{a.b,a:b:{a:b:g:1}}",
        "x:{a.b,a:b:{g:1}}",
        "x:{a.b,a:b:{a:c:1}}",
        "x:{a.b,a:b:{a:b:{a:b:g:1}}}",
        "x:{a.b,a:b:{a:b:g:1},out:g}",
        "x:{a.b,a:b:{a:{if true {b:g:1}}}}",
        "x:{a.b,a:b:{a:b:g:1},a:b:h:2}",
        "x:{a.b,a:{if true {b:a:b:g:1}}}",
        "x:{a.b,a:b:{a:b:g:1},a:b:g:int}",
        "x:{a.b,a:b:{if true {a:b:g:1}}}",
        "x:{a.b.c,a:b:c:a:b:c:g:1}",
        "x:{a.b,a:b:{a:b:g:1},if true {a:b:h:2}}",
        "x:{c.d,c:d:c:(\"d\"):g:1}",
        "x:{c.d,c:d:c:{if true {d:g:1}}}",
        "x:{c.d,c:d:{}, if true {c:(\"d\"):g:1}}",
        "x:{c[0],c:[{}],if true {c:[{g:1}]}}",
        "x:{c.d.f,c:d:f:c:(\"d\"):f:g:1}",
        "x:{c.d,c:other,other:d:{}, if true {c:d:g:1}}",
        "x:{c.d,c:other,other:d:{}, if true {other:d:g:1}}",
        "x:{c.d,c:other & {},other:d:{}, if true {c:d:g:1}}",
        "x:{c.d,c:({d:{}}|null) & {}, if true {c:d:g:1}}",
        "x:{c:({d:{}}|null) & {},c:d:g:1}",
        "x:{c:({d:{}}|null),c:d:g:1}",
        "x:{c:({d:{}}|null),c:d:{}}",
        "x:{c:({d:{}}|null),c:{a:1}}",
        "x:{c:({d:{}}|null),c:d:1}",
        "x:{c:({d:{}}|null),c:{d:{g:1}},c.d}",
        "x:{c:({d:{}}|null),c:{d:{g:1}},f:c.d}",
        "x:{c:({d:{}}|null),c:{d:{g:{z:2}}}}",
        "x:{c:({d:{}}|null),c:{d:{g:1,f:2}}}",
    ] {
        compare_export_stats(source)?;
    }
    Ok(())
}

#[test]
fn shared_operand_errors() -> Result<(), String> {
    // When the source changes, loop bindings still refer to its original
    // field. Check both direct reads and validation of composite operands.
    for (source, update) in [
        ("int", "2"),
        ("1", "2"),
        ("*1|int", "2"),
        ("{n:int}", "{n:2}"),
        ("{n:1}", "{n:2}"),
        ("*{n:1}|{n:2}", "{n:2}"),
    ] {
        for read in ["v", "v+1", "v.n", "v.n+1"] {
            compare_export_stats(&format!(
                "y:{source}, b:_, a:{{x:y}}, for k,v in a {{b:{read}, a:x:{update}}}"
            ))?;
        }
    }
    // A reference to a completed value propagates the child error.
    // A binary operator that starts validation also reports the operand.
    for source in [
        "a:{n:1,n:2}, b:a+1",
        "a:{n:1,n:2}, b:1+a",
        "a:x:{n:1,n:2}, b:a.x+1",
        "b:{n:1,n:2}+1",
        "b:1+{n:1,n:2}",
        "a:{x:{n:1,n:2}}, for k,v in a {b:v+1}",
        "a:{n:1,n:2}, x:a, b:x+1",
        "a:{n:1,n:2}, b:(a & {})+1",
        "a:{n:1,n:2}, let x=a,b:x+1",
        "b:a+1,a:{n:1,n:2}",
        "b:1+a,a:{n:1,n:2}",
        "b:a.x+1,a:x:{n:1,n:2}",
        "b:x+1,a:{n:1,n:2},x:a",
        "b:x+1,let x=a,a:{n:1,n:2}",
        "b:_,a:{x:{n:1,n:2}}, for k,v in a {b:v+1}",
        "b:_,a:{x:{n:1,n:2}}, for k,v in a {b:1+v}",
    ] {
        compare_export_stats(source)?;
    }
    Ok(())
}

#[test]
fn late_default_constraints() -> Result<(), String> {
    // A selector must run a static producer before choosing a default.
    // A dynamic field has no such dependency. A shared source must
    // retain its own value when the receiver gets another constraint.
    for source in [
        "b:*1|int\nif b == 1 {b:2}",
        "a:*1|int\nb:a\nif b == 1 {b:2}",
        "b:*1|2\nif b == 1 {b:3,c:1}",
        "b:*1|2\nif b == 1 {c:1}\nif true {(\"b\"):2}",
    ] {
        compare_export_stats(source)?;
    }
    for fields in [
        "a:*{n:1}|{n:2}\nb:a",
        "a:{n:*1|int}\nb:a",
        "b:*{n:1}|{n:2}",
        "b:{n:*1|int}",
        "a:{n:1}\nb:a",
    ] {
        for clauses in [
            "if b.n == 1 {c:1}\nif true {b:n:2}",
            "if b.n == 2 {c:1}\nif true {b:n:2}",
            "if b.n == 1 {b:n:2}",
            "if b.n == 1 {b:k:1,c:1}",
        ] {
            compare_export_stats(&format!("{fields}\n{clauses}"))?;
        }
    }
    for fields in ["b:*1|int", "b:*1|2", "a:*1|int\nb:a", "a:1\nb:a"] {
        for clauses in [
            "if b==1 {b:2,c:1}",
            "if b==1 {c:1}\nif true {b:2}",
            "if true {b:2}\nif b==1 {c:1}",
            "if b==1 {c:1}\nif true {(\"b\"):2}",
        ] {
            compare_export_stats(&format!("{fields}\n{clauses}"))?;
        }
    }
    Ok(())
}

#[test]
fn live_field_refinements() -> Result<(), String> {
    for source in [
        "x:{let y=x,a:1,b:y.a}",
        "x:{a,a:{x:1},a}",
        "x:{c,c:c:g:1}",
        "x:{#D,#D:{a:1}}.a",
        "x:{s:{#D,#D:{a:1}}}.s.a",
        "x:{a:{x:1},b:a & {}}",
        "b: _, a:{x:int}, for k,v in a { b:v+1, a:x:1 }",
        "b: _, a:{x:int}, for k,v in a { a:x:1, b:v+1 }",
        "b: _, a:{x:{v:int}}, for k,v in a { b:v.new, a:x:{v:1,new:2} }",
        "a:{x:1}, if a.x==1 { a:y:2 }, if a.y==2 {a:z:3}",
        "a:{x:1,[string]:int},if a.x==1 {a:y:2}",
        "a:[1,...int], if a[0]==1 {a:[1,2]}",
        "b:_,a:{x:int},for k,v in a {b:v+1,a:x:1}, if true {a:x:1}",
        "a:{x:1},if a.x==1 {a:[string]:string,a:y:2}",
        "b:_,a:{x:int},for k,v in a {b:v+1,a:{if true {x:1}}}",
    ] {
        compare_export_stats(source)?;
    }
    Ok(())
}

#[test]
fn decoded_schema_validation() -> Result<(), String> {
    for body in [
        r#"x:yaml.Validate("1",int)"#,
        r#"x:yaml.Validate("a: 1",{a:int})"#,
        r#"#A:{a:int}, x:yaml.Validate("a: 1",#A)"#,
        r#"x:yaml.Validate("[1,2]",[...int])"#,
        r#"x:yaml.Validate("{}", {a!:int})"#,
        r#"x:yaml.Validate("a: 1",{a:string})"#,
        r#"x:yaml.Validate({a:int}) & "a: 1""#,
        r#"x:yaml.Unmarshal("a: 1")"#,
        r#"x:yaml.Validate("a: 1\n---\na: 2",{a:int})"#,
        r#"x:yaml.Validate("{}",_)"#,
        r#"x:yaml.Validate("1",string)"#,
        r#"x:yaml.Validate("a: 1\na: 2", {a:int})"#,
        r#"x:yaml.ValidatePartial("{}", {a!:int})"#,
        r#"x:yaml.Validate("a: 1",{a:int} & _)"#,
        r#"x:yaml.Validate("a: 1",close({a:int}))"#,
        r#"x:yaml.Validate("{}",close({a:{b:int,c:int}}))"#,
        r#"#S:{a:int},x:yaml.Validate("{}",close(#S))"#,
        r#"x:yaml.Validate("a: 1", {#D,#D:{a:int}})"#,
        r#"x:yaml.Validate("a: 1\nb: 2", {#D,#D:{a:int}})"#,
    ] {
        compare_export_stats(&format!("import \"encoding/yaml\"\n{body}"))?;
    }
    for body in [
        r#"x:json.Validate("{\"a\": 1}",{a:int})"#,
        r#"x:json.Validate("{}", {a!:int})"#,
        r#"x:json.Validate("1",string)"#,
        r#"x:json.Validate("{}", {a:int})"#,
        r#"x:json.Unmarshal("{\"a\":1}")"#,
        r#"x:json.Unmarshal("1")"#,
    ] {
        compare_export_stats(&format!("import \"encoding/json\"\n{body}"))?;
    }
    Ok(())
}

fn compare_export_stats(source: &str) -> Result<(), String> {
    let run = |bin: &str| -> Result<_, String> {
        let out = timeout::output(
            Command::new(bin)
                .args(["export", "-"])
                .env("CUE_STATS_FILE", "-"),
            Some(source),
        )?;
        let mut stream =
            serde_json::Deserializer::from_slice(&out.stderr).into_iter::<serde_json::Value>();
        let stats = stream
            .next()
            .ok_or("missing statistics")?
            .map_err(|e| e.to_string())?;
        let error = out.stderr[stream.byte_offset()..].to_vec();
        Ok((out.status.code(), out.stdout, error, stats["CUE"].clone()))
    };
    assert_eq!(run(env!("CARGO_BIN_EXE_cuecue"))?, run("cue")?, "{source}");
    Ok(())
}

#[test]
fn scheduled_arcs_and_disjunctions() -> Result<(), String> {
    // Measured with Go CUE v0.18.0. Include the same source with different
    // encoders to distinguish validation from reads by MarshalJSON.
    let keys = [
        "Unifications",
        "Conjuncts",
        "ConjunctInfos",
        "Freed",
        "NumCloseIDs",
        "GenerationMismatch",
    ];
    for (command, source, expected) in [
        ("export", "x:[1,2][:1]", [6, 9, 6, 8, 3, 0]),
        ("export", "x:close([1,2][1:])", [7, 10, 7, 9, 3, 0]),
        ("export", "x:len([1,1/0][:1])", [5, 6, 5, 7, 1, 0]),
        ("export", "1|1", [1, 4, 1, 2, 0, 1]),
        ("export", "x:{if false {a:1}}", [3, 2, 2, 3, 0, 0]),
        ("export", "x:{for v in [] {a:v}}", [4, 3, 3, 4, 0, 0]),
        ("export", "a:1,x:{b:a}.b", [4, 5, 4, 5, 1, 0]),
        ("export", "x:{a:1|2}.a == _|_", [4, 6, 4, 6, 0, 0]),
        ("export", "x:({a:1,b:1/0}&{}).a == _|_", [5, 6, 4, 5, 0, 0]),
        ("export", "x:{a:1}.b == _|_", [5, 5, 5, 6, 0, 0]),
        ("export", "a:{x:1}|{x:2},a:x:1", [3, 8, 3, 5, 0, 3]),
        ("def", "a:{x:1}|{x:2},a:x:1", [6, 11, 6, 8, 0, 0]),
        ("export", "a: [1,2]|[1,2]", [6, 8, 6, 5, 0, 5]),
        ("export", "a:{x:1}|{x:1},b:a", [5, 7, 5, 5, 0, 6]),
        ("export", "a:1|1,b:a & 1", [3, 9, 4, 5, 1, 2]),
        ("export", "a:*1|2, b:a|a", [3, 13, 7, 9, 2, 0]),
        ("export", "let A=1 | 1, a:A", [3, 8, 3, 5, 1, 1]),
        ("export", "a: *{x:1}|{x:2}", [4, 6, 4, 6, 0, 0]),
        (
            "export",
            "x: {for k, v in {p: 1, q: 2} {(k): v}}",
            [7, 11, 7, 4, 2, 0],
        ),
        (
            "def",
            "x: {for k, v in {p: 1, q: 2} {(k): v}}",
            [9, 13, 9, 6, 2, 0],
        ),
        ("export", "x: [for v in [1,2] {1}]", [7, 9, 7, 4, 0, 0]),
        (
            "export",
            "x: [for v in [1,2] if v>0 {v}]",
            [7, 11, 9, 4, 2, 0],
        ),
        (
            "def",
            "let X = {a: 1}, b: X.a, c: [for v in [1,2] {v * 2}]",
            [11, 13, 11, 8, 0, 0],
        ),
    ] {
        let stats = command_stats(&[command], source)?;
        for (k, n) in keys.into_iter().zip(expected) {
            assert_eq!(stats["CUE"][k], n, "{command} {source} {k}");
        }
    }
    let yaml = command_stats(&["export", "--out", "yaml"], "a: [1,2]|[1,2]")?;
    assert_eq!(yaml["CUE"]["GenerationMismatch"], 0);
    Ok(())
}

#[test]
fn def_keeps_errors_in_unselected_fields() -> Result<(), String> {
    let out = timeout::output(
        Command::new(env!("CARGO_BIN_EXE_cuecue")).args(["def", "-"]),
        Some("a:{x:1,y:1&2&3}.x"),
    )?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        out.stdout,
        b"a: {\n\tx: 1\n\ty: _|_ // conflicting values 2 and 1 (and 1 more errors)\n}.x\n"
    );
    Ok(())
}

#[test]
fn export_stats_reclaim_lets_and_inline_values() -> Result<(), String> {
    // cue v0.18.0 frees the let and its fields at finalization. A later
    // list comprehension can reuse both node contexts.
    for (source, freed, reused, allocs) in [
        ("a:{x:1,y:2}.x", 5, 0, 5),
        ("x:len({a:1}), y:len({a:2})", 7, 2, 5),
        ("a:[for v in [1,2] {{x:v,y:v+1}.x}]", 10, 3, 10),
        ("x: [for v in [{a:1},{a:2}] {v.a}]", 4, 0, 9),
        ("let X = 1, b: X", 3, 0, 3),
        ("let X = {a: 1}, b: X.a, c: X.a", 5, 0, 5),
        (
            "let X = {a: 1}, b: X.a, c: [for v in [1,2] {v * 2}]",
            7,
            2,
            8,
        ),
    ] {
        let stats = export_stats(source)?;
        let cue = &stats["CUE"];
        assert_eq!(cue["Freed"], freed, "{source}");
        assert_eq!(cue["Reused"], reused, "{source}");
        assert_eq!(cue["Allocs"], allocs, "{source}");
    }
    Ok(())
}

#[test]
fn eval_counts_redirects_along_the_active_parent_chain() -> Result<(), String> {
    for (source, redirects) in [
        ("#A:{a:1},#B:{#A},x:#B & #A", 1),
        ("#A:{a:1},#B:{#A},x:#A & #B", 0),
        ("#A:{a:1},#B:{#A},#C:{#A},x:#B & #C", 1),
        ("#A:{a:1},#B:{#A,#A},x:#B & #A", 2),
        ("#A:{a:1},#B:{#A,#A},x:#A & #B", 1),
        ("#A:{},#B:{#A},x:#B & #A", 0),
        ("#A:{a:1},#B:{#A},x:#B & #A,y:#B & #A", 1),
        ("#A:{a:1},#B:{#A},#C:{c:#B & #A},#D:{#C},x:#D & #C", 2),
        ("#A:{a:1},#B:{#A},x:#B & #A & {}", 0),
        ("#A:{a:1},#B:{#A},x:#A & #B & {}", 1),
        ("#A:{a:1}|{b:2},#B:{#A,#A},x:#B & #A", 2),
        ("#A:{a:1}|{b:2},#B:{#A,#A},x:#A & #B", 1),
        ("#A:{a:1},#B:{#A},x:#A & (#B | #B)", 1),
        ("#A:{a:1},#B:{#A},x:#B & (#A | #A)", 0),
        ("#A:{a:1},#B:{#A},x:(#A & #B) | (#A & #B)", 1),
        ("#A:{a:1},#B:{#A},x:(#B & #A) | (#B & #A)", 0),
        ("#A:{a:1}|{a:1},#B:{#A},x:#A & #B", 0),
    ] {
        let stats = command_stats(&["eval"], source)?;
        assert_eq!(stats["CUE"]["MaxRedirect"], redirects, "{source}");
    }
    Ok(())
}

#[test]
fn export_counts_requirement_sets() -> Result<(), String> {
    for (source, sets, ids) in [
        ("#A:{a:1}, x:#A", 0, 0),
        (
            "@experiment(openlists)\n#X:[{a:1}],y:close(#X[:]) & [{a:1}]",
            2,
            2,
        ),
        ("@experiment(openlists)\n#X:[{a:1}],y:#X[:] & [{a:1}]", 1, 2),
        ("@experiment(openlists)\n#X:[{a:1}],y:close(#X[:])", 1, 1),
        ("A:{a:1}, x:A & {a:1}", 0, 1),
        ("#A:{}, x:#A & {}", 0, 1),
        ("#A:{a:1}, x:#A & {a:1}", 1, 1),
        ("#A:{a:1}, #B:{a:1}, x:#A & #B", 2, 2),
        ("x:close({a:close({b:1})})", 2, 2),
        ("x:close({a:close({_b:close({c:1})})})", 3, 3),
        ("x:close({a:1}) & {_b:close({c:1})}", 1, 2),
    ] {
        let stats = export_stats(source)?;
        assert_eq!(stats["CUE"]["MaxReqSets"], sets, "{source}");
        assert_eq!(stats["CUE"]["NumCloseIDs"], ids, "{source}");
    }
    Ok(())
}

#[test]
fn export_validates_before_ordering_fields() -> Result<(), String> {
    let required = "b: field is required but not present:\n    -:1:15\n";
    for (source, error, edges) in [
        ("a: {p:1,q:2}, b!:int", required, 0),
        ("a: {p:1,q:2}, b:2", "", 2),
    ] {
        let out = timeout::output(
            Command::new(env!("CARGO_BIN_EXE_cuecue"))
                .args(["export", "-"])
                .env("CUE_STATS_FILE", "-"),
            Some(source),
        )?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.success(), error.is_empty(), "{stderr}");
        assert_eq!(out.stdout.is_empty(), !error.is_empty());
        let json = stderr
            .strip_suffix(error)
            .ok_or_else(|| stderr.to_string())?;
        let stats: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        assert_eq!(stats["CUE"]["OrderEdges"], edges, "{source}");
    }
    Ok(())
}

#[test]
fn production_stats_ignore_test_files() -> std::io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_cuecue"))
        .args(["export", "-"])
        .env("CUE_STATS_FILE", "-")
        .env("CUE_TEST_MEMSTATS", "missing-memstats.json")
        .env("CUE_TEST_SYSUSAGE", "missing-sysusage.json")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stats: serde_json::Value = serde_json::from_slice(&output.stderr)?;
    assert!(stats["Go"]["AllocBytes"].as_u64().is_some_and(|n| n > 0));
    Ok(())
}

#[test]
fn get_go_constants_and_recursive_types() -> std::io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/getgo");
    for (pkg, error, flags) in [
        (".", None, &[][..]),
        ("./methodscope", Some("invalid copy:"), &[][..]),
        ("./invalid", Some("invalid recursive type"), &[][..]),
        ("./generic", None, &[][..]),
        ("./generic", None, &["--codec=jsonv2"][..]),
    ] {
        let run = |bin: &str| {
            Command::new(bin)
                .current_dir(&dir)
                .args(["get", "go", "--outfile", "-"])
                .args(flags)
                .arg(pkg)
                .output()
        };
        let oracle = run("cue")?;
        let rust = run(env!("CARGO_BIN_EXE_cuecue"))?;
        for out in [&oracle, &rust] {
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.success(), error.is_none(), "{stderr}");
            if let Some(message) = error {
                assert!(stderr.contains(message), "{stderr}");
            }
        }
        assert_eq!(rust.status.code(), oracle.status.code());
        assert_eq!(rust.stderr, oracle.stderr);
        assert_eq!(rust.stdout, oracle.stdout);
    }
    Ok(())
}

/// Compare every package selected by the host Go toolchain. Run sequentially
/// because both extractors load the import graph for each package.
#[test]
fn get_go_standard_library() -> std::io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/getgo");
    let command = |bin: &str| {
        let mut cmd = Command::new(bin);
        cmd.current_dir(&dir)
            .env("CGO_ENABLED", "0")
            .env("GOWORK", "off")
            .env("GOPROXY", "off")
            .env("GOMAXPROCS", "2");
        cmd
    };
    let list = command("go").args(["list", "std"]).output()?;
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let packages = String::from_utf8(list.stdout).expect("Go package paths");
    let mut failures = Vec::new();
    let mut count = 0;
    for pkg in packages.lines() {
        let run = |bin: &str| {
            command(bin)
                .args(["get", "go", "--outfile", "-", pkg])
                .output()
        };
        let oracle = run("cue")?;
        let rust = run(env!("CARGO_BIN_EXE_cuecue"))?;
        count += 1;
        if !oracle.status.success()
            || rust.status != oracle.status
            || rust.stderr != oracle.stderr
            || rust.stdout != oracle.stdout
        {
            let at = rust
                .stdout
                .iter()
                .zip(&oracle.stdout)
                .position(|(a, b)| a != b)
                .unwrap_or(rust.stdout.len().min(oracle.stdout.len()));
            failures.push(format!(
                "{pkg}: stdout first difference or end at byte {at}, cue {} {}, cuecue {} {}",
                oracle.status,
                String::from_utf8_lossy(&oracle.stderr),
                rust.status,
                String::from_utf8_lossy(&rust.stderr)
            ));
        }
    }
    assert!(count > 0);
    eprintln!(
        "get go: {}/{} standard packages match",
        count - failures.len(),
        count
    );
    assert_eq!(failures.len(), 0, "{}", failures.join("\n"));
    Ok(())
}

const GO_DECLARATIONS: &[(&str, bool)] = &[
    (
        "type F func(bool)(bool,bool)\nvar int F\nvar X,Y=int(true)",
        true,
    ),
    (
        "func f()(bool,bool){return true,false}\nvar int=f\nvar A,B=int()",
        true,
    ),
    (
        "const ( A = `  hey    you\nworld\n\n third line!\n`; B = ' '; C = `a   b`; D )",
        true,
    ),
    ("type X int\ntype X string", false),
    ("var A int\nfunc A(){}", false),
    ("var A,A int", false),
    ("type T struct{Y int;Y bool}", false),
    ("type T struct{A;A}\ntype A int", false),
    ("type T struct{X int}\nfunc (T) X(){}", false),
    ("type T int\nfunc (T) X(){}\nfunc (*T) X(){}", false),
    ("type T interface{M();M()}", false),
    ("func F(a int,a float64){}", false),
    ("func F(a int)(a int){return}", false),
    ("type T int\nfunc (t T) F(t int){}", false),
    ("type T[T,T any] int", false),
    ("type T struct{X Nope}", false),
    ("const A=Missing", false),
    ("var A Missing", false),
    ("type T Missing", false),
    ("type T = Missing", false),
    ("type A int\nfunc init(a int){}", false),
    ("var init int", false),
    ("type init int", false),
    ("type T int\nfunc (T) init(){}", true),
    ("type A []A", true),
    ("type A struct{X A}", false),
    ("type A A", false),
    ("type A B\ntype B A", false),
    ("var X,Y=1", false),
    ("const X,Y=1", false),
    ("const X=1,2", false),
    ("const (A=1;B,C)", false),
    ("const A", false),
    ("const A int", false),
    ("const A=A", false),
    ("const A=B\nconst B=A", false),
    ("type T struct{ X int }\nvar X = T{X:1}", true),
    ("import \"fmt\"\nvar fmt int", false),
    ("import \"fmt\"", true),
    ("import f \"fmt\"\nimport f \"io\"", false),
    ("type T struct{_ int; _ bool}", true),
    ("func F(x int, y ...int){}", true),
    ("const (A,B=1,2;C)", false),
    ("import f \"fmt\"\nvar f int", false),
    ("import . \"fmt\"\ntype Stringer int", false),
    ("import init \"fmt\"", false),
    ("import _ \"fmt\"\nimport _ \"fmt\"", true),
    ("func init()", false),
    ("func init[T any](t T){}", false),
    ("func init(){}\nfunc init(){}", true),
    ("func () F(){}", false),
    ("type T int\nfunc (t,r T) F(){}", false),
    ("type T[A any] int\nfunc (t T[A]) M(A int){}", false),
    ("type A int\ntype T struct{ *A; A }", false),
    ("type T struct{X struct{Y int;Y bool}}", false),
    ("type T interface{M(int);M(string)}", false),
    ("type T interface{_()}", false),
    ("type T func(a int,a float64)", false),
    ("type T struct{ F func(a int,a float64)}", false),
    ("var A,B,C=1,2", false),
    ("var A,B=1,2,3", false),
    ("var A,B=func()(int,int){return 1,2}()", true),
    ("var A,B = f()\nfunc f()int{return 0}", false),
    ("const A,B", false),
    ("const (A int=1;B int)", false),
    ("const A,B int=1", false),
    ("const (A=1;B,C;D,E)", false),
    ("const A=1+2,3+4", false),
    ("const X=1\nvar X bool\nfunc X(){}", false),
    ("type T struct{X int;X int;X int}", false),
    (
        "type T int\ntype Alias=T\nfunc (T) X(){}\nfunc (Alias) X(){}",
        false,
    ),
    ("type T interface{ M(a int,a int) }", false),
    ("type T struct{A int;A int}\nvar Q int=\"x\"", false),
    ("type A B; type B A", false),
    ("type A struct { B B }; type B struct { A A }", false),
    ("type A = *A", false),
    ("type A = *B; type B = A", false),
    ("type A B; type B = A", false),
    ("type A[T any] struct{ V A[T] }", false),
    ("type Box[T any] struct{ V T }; type T Box[T]", false),
    ("type A = B; type B = A", false),
    ("type A struct{*A}", true),
    ("type A = struct {A *A}", false),
    ("type A = *B; type B A", true),
    ("type T interface{T}", false),
    ("type T [1]T", false),
    ("type Pair[X,Y any] struct{}; type T Pair[int]", false),
    (
        "type Pair[X,Y any] struct{}; type T Pair[int,bool,string]",
        false,
    ),
    ("type Pair[X,Y any] struct{}; type T Pair", false),
    (
        "type Pair[X,Y any] struct{}; func (p *Pair[X]) M(){}",
        false,
    ),
    ("type X int; type T X[string]", false),
    ("type T struct{F map[Missing]Bad}", false),
    ("type T[X any] X", false),
    ("type T[V any] struct{F V}; var _ = T[int,int]{}", false),
    ("type T struct{F und.NotThere}", false),
    ("type A = []A", false),
    ("type A [0]B; type B struct{ Field A }", false),
    (
        "type T struct{ Next *T; Children []T; Map map[string]T; Fn func() T; C chan T }",
        true,
    ),
    (
        "type Box[T any] struct{ V T }; type Nested Box[Box[int]]",
        true,
    ),
    ("type I interface{Next() I}", true),
    ("type T struct{ F map[string][]*Unknown }", false),
    ("type T struct {F []struct{A int;A string}}", false),
    ("type T[A any] struct{V A};func (t T[V]) M(v V){}", true),
    ("type T = struct{A int}", true),
    ("var A=B;var B=A", false),
    ("const (A=B;B)", false),
    ("const A=A+B;const B=A", false),
    ("var A=F(B)", false),
    ("var A=iota", false),
    ("const A=nil", false),
    ("var A=[...]int{1:A}", false),
    ("var A=[...]struct{Q int}{{Q:1}}", true),
    ("var A=func()int{return A}()", true),
    ("const A=len([1]int{A})", true),
    ("var A,B = (1+2)", false),
    ("var A,B,C = 3", false),
    ("var A,B=1+2", false),
    ("var A=f()\nfunc f()(int,bool){return 1,true}", false),
    ("var A,B,C=f()\nfunc f()(int,bool){return 1,true}", false),
    ("var A,B=f()\nfunc f(){}", false),
    ("var A,B=int(1)", false),
    ("var A,B=len(\"a\")", false),
    ("var A,B=func()int{return 0}()", false),
    ("var A,B = []int{1}[0]", false),
    ("var m map[string]int\nvar A,B,C=m[\"a\"]", false),
    ("var c chan int\nvar A,B,C=<-c", false),
    ("var A,B= (f())\nfunc f()int{return 0}", false),
    ("var A,B= F[int](1)\nfunc F[T any](v T)T{return v}", false),
    ("var A=1+2,3+4", false),
    ("var A,B=unknown()", false),
    ("var A,B = 1==1", false),
    ("var A,B= true", false),
    ("var a,b = foo\nvar foo int", false),
    ("var A,B= [1]int{}", false),
    ("var A,B = f()\nvar f func() int", false),
    ("var A = f()\nfunc f(){}", false),
    ("var A,B=f(),1\nfunc f()(int,bool){return 1,true}", false),
    ("import \"fmt\";var A=fmt.Missing", false),
    ("import f \"fmt\";var A=f.XYZ", false),
    ("var A=copy", false),
    ("var A=_", false),
    ("const (A=Missing;B)", false),
    (
        "func F[X any](x X) X{return x}; var _ = F[int,int](1)",
        false,
    ),
    ("func F[X,Y any](x X,y Y){}; var _ = F[int](1,2)", false),
    ("type T[X any] struct{Y T[X,Z]}", false),
    ("var _=Missing{}", false),
    ("var A,B=F()", false),
    ("var A,B=F(B)", false),
    ("type T struct{F map[string]T}", true),
    ("type T struct{A []T}", true),
    ("var A int = 1", true),
    ("func F(x int, y string)(r int,err error){return}", true),
    ("var x int; var X = x", true),
    ("type T struct{Field *struct{T}}", true),
    ("type T struct{T *T}", true),
    (
        "func F[X any](x X) X{return x}; var _ = F[Bad,int](1)",
        false,
    ),
    (
        "func F[X any](x X) X{return x}; var _ = F[int,Bad](1)",
        false,
    ),
    ("type T[A any] struct{ V T[Missing] }", false),
    ("type T[X any] struct{ V T[X,X] }", false),
    ("type T[X any] struct{ V *T[X] }", true),
    ("type T[A any] struct{ A A }", true),
    ("type T[A any] struct{};var _ = T[int]{}", true),
];

const GO120: &[(&str, bool)] = include!("getgo/go120.rs");
const PROMOTED_GO127: &[(&str, bool)] = include!("getgo/promoted_go127.rs");
const NEW_GO126: &[(&str, bool)] = include!("getgo/new_go126.rs");
const UNSAFE_VERSIONS: &[(&str, Option<u32>)] = include!("getgo/unsafe_versions.rs");
const GO125: &[&[(&str, bool)]] = &[
    GO_DECLARATIONS,
    include!("getgo/constraints.rs"),
    include!("getgo/inference.rs"),
    include!("getgo/unsafe.rs"),
    include!("getgo/operators.rs"),
    include!("getgo/indices.rs"),
    include!("getgo/assignments.rs"),
    include!("getgo/numeric.rs"),
    include!("getgo/extrema.rs"),
    include!("getgo/builtins.rs"),
    include!("getgo/builtin_constraints.rs"),
    include!("getgo/make.rs"),
    include!("getgo/interfaces.rs"),
    include!("getgo/builtin_values.rs"),
    include!("getgo/conversions.rs"),
    include!("getgo/typeexpr.rs"),
    include!("getgo/expressions.rs"),
    include!("getgo/arrays.rs"),
    include!("getgo/maps.rs"),
    include!("getgo/bodies.rs"),
    include!("getgo/struct_literals.rs"),
    include!("getgo/methods.rs"),
    include!("getgo/higher.rs"),
];

#[path = "getgo/operands.rs"]
mod operands;

fn check_builtin_arguments(
    check: impl Fn(&str, bool) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for src in [
        "func f[A,B any](A,B){}; var V=new(f[int])",
        "func f[S ~[]E,E any](s S){}; var V=clear(f[[]int])",
        "func f[A,B any](A,B){}; var V=clear(f[int])",
    ] {
        check(src, false)?;
    }
    for call in [
        "new(f)",
        "copy([]int{},f)",
        "clear(f)",
        "delete(map[any]int{},f)",
        "clear(f[int])",
    ] {
        check(&format!("func f[T any](T){{}}; var V={call}"), false)?;
    }
    let invalid_call = |name: &str, args: &str| {
        check(
            &format!("func f()(int,int);func g();var V={name}({args})"),
            false,
        )
    };
    for name in [
        "len", "copy", "append", "complex", "min", "print", "delete", "recover",
    ] {
        for args in [
            "bad,1/0", "1/0,bad", "bad,int", "int,bad", "f(),g()", "f(),1/0",
        ] {
            invalid_call(name, args)?;
        }
    }
    for args in [
        "g(),f()",
        "g(),g()",
        "f(),f()",
        "g(),1/0",
        "f(),bad",
        "bad,f()",
        "g(),bad",
        "bad,g()",
        "f(),int",
        "int,f()",
        "1/0,f()",
        "len(1),f()",
        "f(),len(1)",
        "1/0,1/0",
        "g(),nil",
    ] {
        invalid_call("copy", args)?;
    }
    Ok(())
}

// Indexing returns an element of known size. Slicing an array returns
// []E, while slicing a slice or string parameter retains variable size.
fn check_generic_indices(check: impl Fn(&str, bool) -> std::io::Result<()>) -> std::io::Result<()> {
    for (bound, valid) in [
        ("~[]int", &["[0]", "[3]"][..]),
        ("~string", &["[0]", "[3]"]),
        ("~[]byte|~string", &["[0]", "[3]"]),
        ("~[2]int", &["[0]", "[:]", "[0:1:2]"]),
        ("~*[2]int", &["[0]", "[:]", "[0:1:2]"]),
        ("~[2]int|~[4]int", &["[0]"]),
        ("~[]int|~[4]int", &["[0]", "[3]"]),
        ("~string|~[]int", &[]),
        ("~map[string]int", &[r#"["x"]"#]),
        ("~map[int]string", &["[0]", "[3]"]),
        ("~map[int]int|~map[uint]int", &[]),
        ("~map[int]int|~[]int", &[]),
        ("~int", &[]),
        ("any", &[]),
        ("~[]int|~[]string", &[]),
    ] {
        for index in ["[0]", "[3]", r#"["x"]"#, "[:]", "[0:3]", "[0:1:2]"] {
            let src = format!(
                r#"import "unsafe"; type A[T {bound}] [unsafe.Sizeof([]T{{}}[0]{index})]byte"#
            );
            check(&src, valid.contains(&index))?;
        }
    }
    Ok(())
}

#[test]
fn get_go_declarations() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-decls-{}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::write(dir.join("go.mod"), "module mod.test/app\n\ngo 1.25\n")?;
    let run = |bin: &str| {
        Command::new(bin)
            .current_dir(&dir)
            .args(["get", "go", "--outfile", "-", "."])
            .output()
    };
    let comparisons = std::cell::Cell::new(0usize);
    let failures = std::cell::Cell::new(0usize);
    let check = |decls: &str, valid: bool| -> std::io::Result<()> {
        fs::write(dir.join("p.go"), format!("package p\n{decls}\n"))?;
        let oracle = run("cue")?;
        let rust = run(env!("CARGO_BIN_EXE_cuecue"))?;
        // Report every mismatch, including a reference crash on invalid input.
        if oracle.status.code() != Some(i32::from(!valid)) || rust != oracle {
            failures.set(failures.get() + 1);
            eprintln!("{decls} (valid = {valid})\nGo: {oracle:?}\nRust: {rust:?}");
        }
        comparisons.set(comparisons.get() + 1);
        Ok(())
    };
    for &cases in GO125 {
        for &(decls, valid) in cases {
            check(decls, valid)?;
        }
    }
    check_builtin_arguments(check)?;
    operands::check_operand_diagnostics(check)?;
    check_generic_indices(check)?;
    check_go_reference_limits(&dir, run)?;
    check_go_versions(&dir, check)?;
    fs::remove_dir_all(dir)?;
    assert_eq!(
        failures.get(),
        0,
        "of {} Go declarations",
        comparisons.get()
    );
    eprintln!(
        "get go: {} exact declaration comparisons",
        comparisons.get()
    );
    Ok(())
}

fn check_go_reference_limits(
    dir: &std::path::Path,
    run: impl Fn(&str) -> std::io::Result<std::process::Output>,
) -> std::io::Result<()> {
    // go/types assigns defaults by iterating a map. A and B share one
    // inferred type, so either of the two assignments can fail first.
    let path = dir.join("p.go");
    fs::write(
        &path,
        r#"package p
func G[X any](x X)X{return x};func F[A,B any](f func(A)B,g func(B)A,x A,y B)B{return f(x)};var V=F(G,G,1,"s")
"#,
    )?;
    let source = path.canonicalize()?;
    let errors = [
        format!(
            "{}:2:104: cannot use 1 (untyped int constant) as string value in argument to F\n",
            source.display()
        ),
        format!(
            "{}:2:106: cannot use \"s\" (untyped string constant) as int value in argument to F\n",
            source.display()
        ),
    ];
    for bin in ["cue", env!("CARGO_BIN_EXE_cuecue")] {
        let out = run(bin)?;
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout.as_slice(), b"");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(errors.iter().any(|e| e == &stderr), "{bin}: {stderr}");
    }
    // Go 1.27.4 panics while computing these array lengths. Keep the
    // reference failure visible and check Rust's result independently.
    for (decl, diagnostic) in [
        (
            "type A[T any] [len(A[T]{})]T",
            Some("28: invalid recursive type: A refers to itself"),
        ),
        (
            "type A [len((*A)(nil))]int",
            Some("31: invalid array length len((*A)(nil))"),
        ),
        ("type A [len([1]A{{}})]int", None),
    ] {
        fs::write(
            &path,
            format!("package p\nvar V=[...]any{{func(){{{decl}}}}}\n"),
        )?;
        let reference = run("cue")?;
        assert!(
            !reference.status.success() && reference.stderr.starts_with(b"panic:"),
            "{decl}"
        );
        let result = run(env!("CARGO_BIN_EXE_cuecue"))?;
        if let Some(message) = diagnostic {
            assert_eq!(result.status.code(), Some(1), "{decl}");
            assert_eq!(result.stdout, b"");
            assert_eq!(
                String::from_utf8_lossy(&result.stderr),
                format!("{}:2:{message}\n", source.display())
            );
        } else {
            // The outer array has one element regardless of the element size.
            fs::write(&path, "package p\nvar V=[...]any{func(){type A [1]int}}\n")?;
            let equivalent = run("cue")?;
            assert!(equivalent.status.success() && result.status.success());
            assert_eq!(result.stdout, equivalent.stdout);
            assert_eq!(result.stderr, equivalent.stderr);
        }
    }
    Ok(())
}

fn check_go_versions(
    dir: &std::path::Path,
    check: impl Fn(&str, bool) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let set_version = |minor| {
        fs::write(
            dir.join("go.mod"),
            format!("module mod.test/app\n\ngo 1.{minor}\n"),
        )
    };
    for minor in [25, 26] {
        set_version(minor)?;
        operands::check_new_operands(minor, &check)?;
    }
    for (minor, cases) in [(27, PROMOTED_GO127), (26, NEW_GO126), (20, GO120)] {
        set_version(minor)?;
        for &(decls, valid) in cases {
            check(decls, valid)?;
        }
    }
    for (decls, minimum) in [
        ("type A[T comparable] []T; var V A[any]", 20),
        ("type A[T comparable] []T; var V A[struct{X any}]", 20),
        (
            "func F[T,U any](v T,u U)T{return v};var V func(int,string)int=F[int]",
            21,
        ),
        (
            "func F[T any](v T)T{return v};func G(f func(int)int)int{return f(1)};var V=G(F)",
            21,
        ),
        ("type A[T any] = []T", 23),
        ("type A[T interface{}] []T", 18),
        ("var V any", 18),
        ("type A[T interface{}] []T; var V A[int]", 18),
        ("type A[T comparable] []T", 18),
        ("func F[T any](t T) T { return t }", 18),
        ("type A = any", 18),
        ("type A[T,U any] = map[int]U", 23),
        ("type A[T interface{}] []T;type B A[int]", 18),
        ("type A[T ~int] []T", 18),
        ("type A[T int] []T", 18),
        ("type A[T any] []T; var V A[int]", 18),
        ("type X interface{~int|string}", 18),
        ("func F[T any](x T)T{return x};var V=F(1)", 18),
        ("func F[T any](x T)T{return x};var V=F[int](1)", 18),
        ("func F[T any](x T)T{return x};var V func(int)int=F", 21),
        ("type A int; func (A) M[T any](T){}", 27),
    ] {
        for minor in [minimum - 1, minimum] {
            set_version(minor)?;
            check(decls, minor >= minimum)?;
        }
    }
    for minor in [16, 17, 19, 20] {
        set_version(minor)?;
        for (decls, minimum) in [
            ("type any = int;var V any", 0),
            ("type comparable int;var V comparable", 0),
            ("var s []int;var V=[2]int(s)", 20),
            ("var s []int;var V=(*[2]int)(s)", 17),
            ("type A [3]int;var s []int;var V=A(s)", 20),
            ("type A [3]int;var s []int;var V=(*A)(s)", 17),
        ] {
            check(decls, minor >= minimum)?;
        }
        for &(decls, minimum) in UNSAFE_VERSIONS {
            check(decls, minimum.is_some_and(|v| minor >= v))?;
        }
    }
    Ok(())
}

#[test]
fn get_go_constant_errors() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-ordered-{}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::write(dir.join("go.mod"), "module mod.test/app\n\ngo 1.25\n")?;
    for expr in [
        "const C = min()",
        "const C = max(true,false)",
        r#"const C = max(1,"x")"#,
        "const C = min(uint16(2),int32(1))",
        "const C = max(1i,1i)",
        "const C = min(1,true)",
        "const C = min(uint8(2),-1)",
        "const C = max(n,0)",
        "const C = min(1.5,int(3))",
        r#"const C = max(1.0,"x")"#,
        "const C = max([]int{1},[]int{2})",
        "const C int = 1.5",
        "const C uint8 = 256.0",
        "var C int = 1.2e-5",
        "const C byte = 0xfff",
        "var C float32 = 1e40",
        "const C float64 = 1e1000",
        "const C = real(true)",
        "const C = imag(float32(1))",
        "const C = real(n)",
        "const C = real(1,2)",
        "var V int = min(1<<n, float32(0))",
        "var V float32 = max(1<<n, 2.0)",
        "var V float32 = min(1<<n, 2<<n)",
        "var V int = complex(1<<n, 1<<n)",
        "var V int = real(1<<n)",
        "var V string = min(0, 256, uint8(1))",
        "var V = real(1<<n)",
        "var V = imag(1<<n)",
        "var V = complex(1<<n, 1)",
        "var V = complex(float32(1), 1<<n)",
        "var V = max(1<<n, float32(1))",
        "var V = min(1<<n, 2.0)",
        "var V = append([]float64{}, 1<<n)",
        "const C = complex(1)",
        "const C = complex(float32(1),float64(2))",
        "const C = complex(1,2i)",
        "const C = complex(float32(1),true)",
        "const C = complex(float32(1),2i)",
        "const C = complex(1e40,float32(0))",
        "const C = complex(int(1),int(2))",
        "const C = int(2+1i)",
        "const C = complex64(1+1e40i)",
        "const C = complex64(1e38)*10",
        "const C = complex64(1)*complex128(2)",
        "const C = min(1+2i,2)",
        "const C = 1i/0i",
        "const C = 1i+float32(1)",
        "const C = 2i<<1",
        "const C = 1<<1i",
        "const C = int8(256)",
        "const C = uint8(1)+256",
        "const C int = 0x1p-1",
    ] {
        fs::write(dir.join("p.go"), format!("package p\nvar n int\n{expr}\n"))?;
        let run = |bin: &str| {
            Command::new(bin)
                .current_dir(&dir)
                .args(["get", "go", "--outfile", "-", "."])
                .output()
        };
        let oracle = run("cue")?;
        let rust = run(env!("CARGO_BIN_EXE_cuecue"))?;
        assert!(!oracle.status.success(), "{expr}");
        assert_eq!(rust.status.code(), oracle.status.code(), "{expr}");
        assert_eq!(rust.stdout, oracle.stdout, "{expr}");
        assert_eq!(
            String::from_utf8_lossy(&rust.stderr),
            String::from_utf8_lossy(&oracle.stderr),
            "{expr}"
        );
    }
    fs::remove_dir_all(dir)
}

#[test]
fn get_go_channel_constraints_report_the_unsupported_type() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-channel-{}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::write(dir.join("go.mod"), "module mod.test/app\n\ngo 1.25\n")?;
    for (decl, channel) in [
        ("type A[T ~chan int] []T", "chan int"),
        ("type A[T ~chan int] struct{Val T}", "chan int"),
        (
            "import \"unsafe\"; type A[byte ~chan uint16] [unsafe.Sizeof(<-[]byte{}[0])]byte",
            "chan uint16",
        ),
        (
            "import \"unsafe\"; type A[byte ~<-chan float64] [unsafe.Sizeof(<-[]byte{}[0])]byte",
            "<-chan float64",
        ),
    ] {
        fs::write(dir.join("p.go"), format!("package p\n{decl}\n"))?;
        let col = decl.find(channel).expect("channel type") + 1;
        let output = Command::new(env!("CARGO_BIN_EXE_cuecue"))
            .current_dir(&dir)
            .args(["get", "go", "--outfile", "-", "."])
            .output()?;
        assert_eq!(output.status.code(), Some(1), "{decl}");
        assert_eq!(output.stdout, b"");
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.ends_with(&format!(
                "p.go:2:{col}: cannot represent channel type {channel} in CUE\n"
            )),
            "{err}"
        );
    }
    fs::remove_dir_all(dir)
}

#[test]
fn get_go_complex_dependencies() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("cuecue-complex-{}", std::process::id()));
    fs::create_dir(&dir)?;
    fs::write(dir.join("go.mod"), "module mod.test/app\n\ngo 1.25\n")?;
    fs::write(
        dir.join("p.go"),
        "package p\nconst Z complex64 = 3+4i\nconst X = real(Z*Z)\nconst Y = imag(Z/2)\n",
    )?;
    let run = |bin: &str, opts: &[&str]| {
        Command::new(bin)
            .current_dir(&dir)
            .args(["get", "go", "--outfile", "-"])
            .args(opts)
            .arg(".")
            .output()
    };
    let opts = ["--exclude=^Z$"];
    let oracle = run("cue", &opts)?;
    let rust = run(env!("CARGO_BIN_EXE_cuecue"), &opts)?;
    assert!(oracle.status.success() && rust.status.success());
    assert_eq!(rust.stdout, oracle.stdout);
    assert_eq!(rust.stderr, oracle.stderr);
    // Go CUE panics on direct complex output. Return a normal CLI error
    // and identify the unrepresentable value at its declaration.
    let check_direct = |pos: &str, value: &str| -> std::io::Result<()> {
        let direct = run(env!("CARGO_BIN_EXE_cuecue"), &[])?;
        assert_eq!(direct.status.code(), Some(1));
        assert_eq!(direct.stdout, b"");
        assert!(String::from_utf8_lossy(&direct.stderr).ends_with(&format!(
            "p.go:{pos}: cannot represent complex constant {value} in CUE\n"
        )));
        Ok(())
    };
    check_direct("2:21", "(3 + 4i)")?;
    for (decls, value) in [
        ("const x=1i;const V=imag(x)", "(0 + 1i)"),
        ("const x=complex(1,2);const V=real(x)", "(1 + 2i)"),
    ] {
        fs::write(dir.join("p.go"), format!("package p\n{decls}\n"))?;
        let oracle = run("cue", &[])?;
        assert!(!oracle.status.success());
        assert!(
            String::from_utf8_lossy(&oracle.stderr)
                .starts_with(&format!("panic: failed to parse {value}:"))
        );
        check_direct("2:9", value)?;
        let opts = ["--exclude=^x$"];
        let oracle = run("cue", &opts)?;
        let rust = run(env!("CARGO_BIN_EXE_cuecue"), &opts)?;
        assert!(oracle.status.success() && rust.status.success());
        assert_eq!(rust.stdout, oracle.stdout);
        assert_eq!(rust.stderr, oracle.stderr);
    }
    fs::remove_dir_all(dir)
}

#[test]
fn get_go_target_layout() -> std::io::Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/getgo");
    for arch in [
        "386", "amd64", "arm", "arm64", "loong64", "mips", "mips64", "mips64le", "mipsle", "ppc64",
        "ppc64le", "riscv64", "s390x", "wasm",
    ] {
        let os = if arch == "wasm" { "js" } else { "linux" };
        let wide = !matches!(arch, "386" | "arm" | "mips" | "mipsle");
        let run = |bin: &str, pkg: &str| {
            Command::new(bin)
                .current_dir(&dir)
                .env("GOOS", os)
                .env("GOARCH", arch)
                .env("CGO_ENABLED", "0")
                .args(["get", "go", "--outfile", "-", pkg])
                .output()
        };
        for (pkg, valid) in [
            ("./layout", true),
            ("./calls", true),
            ("./extrema", true),
            ("./shadow", true),
            ("./complex", true),
            ("./large", wide),
            ("./offsets", true),
            ("./lengths", wide),
            ("./oversized", false),
            ("./indirect", false),
            ("./nonconstant", false),
            ("./slicelen", false),
            ("./stringcap", false),
            ("./stringcall", false),
        ] {
            let oracle = run("cue", pkg)?;
            let rust = run(env!("CARGO_BIN_EXE_cuecue"), pkg)?;
            for out in [&oracle, &rust] {
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert_eq!(out.status.success(), valid, "{os}/{arch} {pkg}: {stderr}");
            }
            assert_eq!(rust.stdout, oracle.stdout, "{os}/{arch} {pkg}");
            assert_eq!(rust.stderr, oracle.stderr, "{os}/{arch} {pkg}");
        }
    }
    Ok(())
}
