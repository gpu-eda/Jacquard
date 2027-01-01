//! `opensta-to-ir` CLI binary.
//!
//! Phase 0 WS2 (Phase 2.1-followup-A): subprocess plumbing is wired but
//! the embedded Tcl driver currently emits a stub dump (header + default
//! corner + `# end`). Real timing-arc extraction is the next slice. The
//! `--from-dump` flag remains as a fixture-driven workflow that
//! regenerates IR from a saved dump without re-running OpenSTA.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use opensta_to_ir::conversion::{Conversion, Inputs};
use opensta_to_ir::dump::DumpDocument;
use opensta_to_ir::opensta::{CornerSpec, Invocation, DEFAULT_CORNER};

const EXIT_OK: u8 = 0;
const EXIT_OPENSTA_FAILED: u8 = 1;
const EXIT_BUILD_FAILED: u8 = 2;
const EXIT_MIN_ARCS_FAILED: u8 = 3;
const EXIT_ARG_INVALID: u8 = 4;

#[derive(Parser, Debug)]
#[command(
    name = "opensta-to-ir",
    about = "Drive OpenSTA and emit Jacquard timing IR",
    long_about = "Phase 0 WS2 preprocessing tool. See \
                  docs/plans/archive/ws2-opensta-to-ir.md."
)]
struct Args {
    /// Liberty cell library files. Repeatable. To split Liberty files
    /// across multiple PVT corners, prefix each with `<corner_name>=`
    /// — e.g. `--liberty typ=typ.lib --liberty slow=ss.lib`. Bare
    /// paths (no `=`) attach to a default corner named "default".
    /// All Liberty files sharing a corner name are loaded into that
    /// corner.
    #[arg(long = "liberty", value_name = "[NAME=]PATH")]
    liberty: Vec<String>,

    /// Verilog netlists. Repeatable.
    #[arg(long = "verilog", value_name = "PATH")]
    verilog: Vec<PathBuf>,

    /// SDF back-annotated delays.
    #[arg(long = "sdf", value_name = "PATH")]
    sdf: Option<PathBuf>,

    /// SPEF parasitics.
    #[arg(long = "spef", value_name = "PATH")]
    spef: Option<PathBuf>,

    /// SDC constraint file.
    #[arg(long = "sdc", value_name = "PATH")]
    sdc: Option<PathBuf>,

    /// Top-level module name.
    #[arg(long = "top", value_name = "NAME")]
    top: Option<String>,

    /// IR output path (.jtir).
    #[arg(
        long = "output",
        value_name = "PATH",
        required_unless_present = "refresh"
    )]
    output: Option<PathBuf>,

    /// Make an existing IR file again from the inputs recorded in it, and
    /// replace it. Fails without touching the file if an input is missing or
    /// has changed. Files older than IR version 0.3 have no such record.
    #[arg(
        long = "refresh",
        value_name = "PATH",
        conflicts_with_all = [
            "liberty", "verilog", "sdf", "spef", "sdc", "top", "output", "from_dump",
        ]
    )]
    refresh: Option<PathBuf>,

    /// Override the OpenSTA executable path. Default: probe via
    /// `scripts/build-opensta.sh --print-binary`, then PATH lookup.
    #[arg(long = "opensta-bin", value_name = "PATH")]
    opensta_bin: Option<PathBuf>,

    /// Read a pre-generated dump file instead of invoking OpenSTA.
    /// Phase 2.1 escape hatch; remains useful for regenerating IR from a
    /// saved dump without OpenSTA installed.
    #[arg(long = "from-dump", value_name = "PATH")]
    from_dump: Option<PathBuf>,

    /// Fail when fewer than this many timing arcs are emitted.
    #[arg(long = "min-arcs", default_value_t = 1, value_name = "N")]
    min_arcs: usize,

    /// Disable the --min-arcs check. For test fixtures only.
    #[arg(long = "allow-empty-parse", default_value_t = false)]
    allow_empty_parse: bool,

    /// Keep the OpenSTA temp directory after the run for debugging.
    #[arg(long = "keep-tmp", default_value_t = false)]
    keep_tmp: bool,

    /// Echo OpenSTA's stdout/stderr to ours.
    #[arg(short = 'v', long = "verbose", default_value_t = false)]
    verbose: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err((code, msg)) => {
            eprintln!("opensta-to-ir: {msg}");
            ExitCode::from(code)
        }
    }
}

fn run(args: &Args) -> Result<u8, (u8, String)> {
    // clap requires one of the two.
    let output = args.refresh.as_ref().or(args.output.as_ref()).unwrap();
    let (doc, conversion) = if let Some(path) = &args.from_dump {
        let text = std::fs::read_to_string(path)
            .map_err(|e| (EXIT_ARG_INVALID, format!("reading {}: {e}", path.display())))?;
        let doc = opensta_to_ir::dump::parse_dump(&text)
            .map_err(|e| (EXIT_BUILD_FAILED, format!("parsing dump: {e}")))?;
        (doc, None)
    } else if let Some(path) = &args.refresh {
        let (conversion, inputs) = read_conversion(path).map_err(|e| (EXIT_ARG_INVALID, e))?;
        let doc = run_opensta(args, &conversion.top, &inputs)?;
        (doc, Some(conversion))
    } else {
        let (top, inputs) = inputs_from_args(args).map_err(|e| (EXIT_ARG_INVALID, e))?;
        let conversion =
            Conversion::record(top, &inputs, output).map_err(|e| (EXIT_ARG_INVALID, e))?;
        if conversion.is_none() {
            eprintln!(
                "warning: an input is a pipe, so the IR won't record its inputs, and \
                 --refresh won't work on it"
            );
        }
        let doc = run_opensta(args, top, &inputs)?;
        (doc, conversion)
    };

    let (buf, stats) =
        opensta_to_ir::builder::build_ir(&doc, env!("CARGO_PKG_VERSION"), conversion.as_ref());

    if !args.allow_empty_parse && stats.arcs < args.min_arcs {
        return Err((
            EXIT_MIN_ARCS_FAILED,
            format!(
                "produced {} timing arcs (--min-arcs {}); pass --allow-empty-parse \
                 for empty-fixture tests",
                stats.arcs, args.min_arcs
            ),
        ));
    }

    let written = if args.refresh.is_some() {
        replace_file(output, &buf)
    } else {
        std::fs::write(output, &buf)
    };
    written.map_err(|e| {
        (
            EXIT_BUILD_FAILED,
            format!("writing {}: {e}", output.display()),
        )
    })?;

    eprintln!(
        "opensta-to-ir: wrote {} ({} corners, {} arcs)",
        output.display(),
        stats.corners,
        stats.arcs
    );
    Ok(EXIT_OK)
}

/// The conversion recorded in an IR file, and its inputs once checked.
fn read_conversion(path: &Path) -> Result<(Conversion, Inputs), String> {
    let buf = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let ir = timing_ir::root_as_timing_ir(&buf)
        .map_err(|e| format!("{} isn't a timing IR: {e}", path.display()))?;
    let conversion = Conversion::from_ir(&ir).ok_or_else(|| {
        format!(
            "{} doesn't record how it was made. Convert the SDF again with --liberty, \
             --verilog, --sdf, --top and --output.",
            path.display()
        )
    })?;
    let inputs = conversion.check_inputs(path).map_err(|e| {
        format!(
            "can't refresh {}: {e}. Convert again from the inputs you want.",
            path.display()
        )
    })?;
    Ok((conversion, inputs))
}

/// Replace a file in one step, so that a failure leaves the old one whole.
fn replace_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // Through a symlink, so that the file it points to is the one replaced.
    let path = path.canonicalize()?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().expect("a file has a parent"))?;
    file.write_all(contents)?;
    file.as_file()
        .set_permissions(std::fs::metadata(&path)?.permissions())?;
    file.persist(&path)?;
    Ok(())
}

fn parse_corner_specs(liberty_args: &[String]) -> Result<Vec<CornerSpec>, String> {
    use indexmap::IndexMap;
    if liberty_args.is_empty() {
        return Err("at least one --liberty is required".into());
    }
    let mut by_name: IndexMap<String, Vec<PathBuf>> = IndexMap::new();
    for arg in liberty_args {
        let (name, path) = match arg.split_once('=') {
            Some((name, path)) => (name.to_string(), path),
            None => (DEFAULT_CORNER.to_string(), arg.as_str()),
        };
        if name.is_empty() {
            return Err(format!(
                "--liberty {arg}: corner name before '=' must be non-empty"
            ));
        }
        by_name.entry(name).or_default().push(PathBuf::from(path));
    }
    Ok(by_name
        .into_iter()
        .map(|(name, liberty)| CornerSpec::named(&name, liberty))
        .collect())
}

fn inputs_from_args(args: &Args) -> Result<(&str, Inputs), String> {
    let corners = parse_corner_specs(&args.liberty)?;
    if args.verilog.is_empty() {
        return Err("at least one --verilog is required".into());
    }
    let top = args.top.as_deref().ok_or("--top <NAME> is required")?;
    let inputs = Inputs {
        corners,
        verilog: args.verilog.clone(),
        sdf: args.sdf.clone(),
        spef: args.spef.clone(),
        sdc: args.sdc.clone(),
    };
    Ok((top, inputs))
}

fn run_opensta(args: &Args, top: &str, inputs: &Inputs) -> Result<DumpDocument, (u8, String)> {
    let located = opensta_to_ir::opensta::locate_and_check(args.opensta_bin.as_deref())
        .map_err(|e| (EXIT_OPENSTA_FAILED, e.to_string()))?;
    if located.version > opensta_to_ir::opensta::MAX_TESTED_OPENSTA_VERSION {
        eprintln!(
            "warning: detected OpenSTA v{}, newer than the latest tested version v{}. \
             Please report any timing discrepancies.",
            located.version,
            opensta_to_ir::opensta::MAX_TESTED_OPENSTA_VERSION
        );
    }
    let invocation = Invocation {
        corners: &inputs.corners,
        verilog: &inputs.verilog,
        sdf: inputs.sdf.as_deref(),
        spef: inputs.spef.as_deref(),
        sdc: inputs.sdc.as_deref(),
        top,
        generator_version: env!("CARGO_PKG_VERSION"),
    };
    let converted =
        opensta_to_ir::opensta::run(&located.binary, &invocation, args.keep_tmp, args.verbose)
            .map_err(|e| (EXIT_OPENSTA_FAILED, e.to_string()))?;
    // --verbose has shown them all.
    if !converted.warnings.is_empty() && !args.verbose {
        eprintln!("warning: {}", converted.warnings);
    }
    if let Some(annotated) = converted.doc.header.sdf_annotated {
        eprintln!("opensta-to-ir: {annotated}");
    }
    Ok(converted.doc)
}
