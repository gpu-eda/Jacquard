//! End-to-end CLI tests using the `--from-dump` escape hatch.
//!
//! Phase 0 WS2 (Phase 2.1): the OpenSTA subprocess invocation isn't wired
//! yet, so these tests exercise the dump → IR pipeline via `--from-dump`.
//! Real-OpenSTA integration tests land in a follow-up commit.

use std::path::{Path, PathBuf};
use std::process::Command;

use opensta_to_ir::builder::build_ir;
use opensta_to_ir::conversion::{Conversion, Inputs};
use opensta_to_ir::dump::parse_dump;
use opensta_to_ir::opensta::CornerSpec;
use tempfile::TempDir;
use timing_ir::root_as_timing_ir;

const FIXTURE: &str = "\
# format-version: 2
# generator-tool: opensta-to-ir 0.1.0
# generator-opensta: fake
# input-files: a.lib
CORNER\t0\tdefault\ttt\t1.0\t25.0
ARC\tu1\tA\tY\t0\t100.0\t110.0\t120.0\t100.0\t110.0\t120.0\tPositive\t\tAsserted
# end
";

const EMPTY_FIXTURE: &str = "\
# format-version: 2
# input-files:
CORNER\t0\tdefault\ttt\t1.0\t25.0
# end
";

fn bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_opensta-to-ir"))
}

#[test]
fn cli_from_dump_writes_ir() {
    let dir = TempDir::new().unwrap();
    let dump_path = dir.path().join("in.osd");
    let out_path = dir.path().join("out.jtir");
    std::fs::write(&dump_path, FIXTURE).unwrap();

    let status = Command::new(bin())
        .arg("--from-dump")
        .arg(&dump_path)
        .arg("--output")
        .arg(&out_path)
        .output()
        .expect("run binary");
    assert_eq!(
        status.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let buf = std::fs::read(&out_path).expect("output file written");
    let ir = root_as_timing_ir(&buf).expect("readable IR");
    assert_eq!(ir.timing_arcs().unwrap().len(), 1);
}

#[test]
fn cli_min_arcs_failure_exit_3() {
    let dir = TempDir::new().unwrap();
    let dump_path = dir.path().join("empty.osd");
    let out_path = dir.path().join("out.jtir");
    std::fs::write(&dump_path, EMPTY_FIXTURE).unwrap();

    let status = Command::new(bin())
        .arg("--from-dump")
        .arg(&dump_path)
        .arg("--output")
        .arg(&out_path)
        .output()
        .expect("run binary");
    assert_eq!(status.status.code(), Some(3));

    // --allow-empty-parse bypasses the check.
    let status_ok = Command::new(bin())
        .arg("--from-dump")
        .arg(&dump_path)
        .arg("--output")
        .arg(&out_path)
        .arg("--allow-empty-parse")
        .output()
        .expect("run binary");
    assert_eq!(status_ok.status.code(), Some(0));
}

#[test]
fn cli_without_required_args_errors() {
    let dir = TempDir::new().unwrap();
    let out_path = dir.path().join("out.jtir");
    // No --liberty / --verilog / --top; OpenSTA path requires all three.
    let status = Command::new(bin())
        .arg("--output")
        .arg(&out_path)
        .output()
        .expect("run binary");
    assert_eq!(status.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&status.stderr);
    assert!(stderr.contains("--liberty"), "stderr: {stderr}");
}

/// Run `--refresh` where it must fail, and check that it leaves the file alone.
fn refresh_error(ir_path: &Path) -> String {
    let before = std::fs::read(ir_path).unwrap();
    let output = Command::new(bin())
        .arg("--refresh")
        .arg(ir_path)
        .output()
        .expect("run binary");
    assert_eq!(output.status.code(), Some(4));
    assert_eq!(std::fs::read(ir_path).unwrap(), before);
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn refresh_needs_the_inputs_it_recorded() {
    let dir = TempDir::new().unwrap();
    let path = |name: &str| dir.path().join(name);
    for name in ["a.lib", "b.v", "c.sdf"] {
        std::fs::write(path(name), name).unwrap();
    }
    let sdf = path("c.sdf");
    let inputs = Inputs {
        corners: vec![CornerSpec::named("default", vec![path("a.lib")])],
        verilog: vec![path("b.v")],
        sdf: Some(sdf.clone()),
        ..Inputs::default()
    };
    let ir_path = path("out.jtir");
    let conversion = Conversion::record("top", &inputs, &ir_path)
        .unwrap()
        .unwrap();
    let doc = parse_dump(FIXTURE).unwrap();
    std::fs::write(&ir_path, build_ir(&doc, "0", Some(&conversion)).0).unwrap();

    let buf = std::fs::read(&ir_path).unwrap();
    let ir = root_as_timing_ir(&buf).unwrap();
    assert_eq!(Conversion::from_ir(&ir).as_ref(), Some(&conversion));
    assert!(conversion.check_inputs(&ir_path).is_ok());

    std::fs::write(path("b.v"), "edited").unwrap();
    std::fs::remove_file(&sdf).unwrap();
    let stderr = refresh_error(&ir_path);
    assert!(stderr.contains("b.v has changed"), "stderr: {stderr}");
    assert!(stderr.contains("c.sdf: No such file"), "stderr: {stderr}");
    assert!(!stderr.contains("a.lib"), "stderr: {stderr}");
}

#[test]
fn refresh_needs_a_record() {
    let dir = TempDir::new().unwrap();
    let ir_path = dir.path().join("out.jtir");
    let doc = parse_dump(FIXTURE).unwrap();
    std::fs::write(&ir_path, build_ir(&doc, "0", None).0).unwrap();
    let stderr = refresh_error(&ir_path);
    assert!(stderr.contains("doesn't record"), "stderr: {stderr}");
}

/// A pipe can only be read once, and OpenSTA has to read it.
#[cfg(unix)]
#[test]
fn a_pipe_is_not_read_for_the_record() {
    use std::os::fd::AsRawFd;
    let (reader, writer) = std::io::pipe().unwrap();
    // Reading it would block, because the writer stays open.
    let inputs = Inputs {
        sdc: Some(PathBuf::from(format!("/dev/fd/{}", reader.as_raw_fd()))),
        ..Inputs::default()
    };
    let dir = TempDir::new().unwrap();
    let conversion = Conversion::record("top", &inputs, &dir.path().join("out.jtir"));
    assert_eq!(conversion, Ok(None));
    drop(writer);
}
