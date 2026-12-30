//! A record of how an IR file was made, so that `--refresh` can make it again.

use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use timing_ir::InputRole;

use crate::opensta::CornerSpec;

/// The top module and inputs of a conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversion {
    pub top: String,
    pub inputs: Vec<InputFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputFile {
    /// Relative to the IR file's directory, or absolute.
    pub path: PathBuf,
    pub role: InputRole,
    /// The corner of a Liberty file. Empty for other roles.
    pub corner: String,
    pub sha256: String,
}

/// The files that a conversion reads.
#[derive(Debug, Default)]
pub struct Inputs {
    pub corners: Vec<CornerSpec>,
    pub verilog: Vec<PathBuf>,
    pub sdf: Option<PathBuf>,
    pub spef: Option<PathBuf>,
    pub sdc: Option<PathBuf>,
}

impl Inputs {
    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        let liberty = self.corners.iter().flat_map(|c| &c.liberty);
        let others = self.sdf.iter().chain(&self.spef).chain(&self.sdc);
        liberty.chain(&self.verilog).chain(others)
    }
}

impl Conversion {
    /// Record a conversion whose IR goes to `output`. `None` if an input is a pipe:
    /// it can only be read once, and OpenSTA has to read it.
    pub fn record(top: &str, from: &Inputs, output: &Path) -> Result<Option<Self>, String> {
        if from.paths().any(|path| path.exists() && !path.is_file()) {
            return Ok(None);
        }
        let base = ir_dir(output)?;
        let mut inputs = Vec::new();
        let mut add = |path: &Path, role, corner: &str| -> Result<(), String> {
            inputs.push(InputFile {
                path: stored_path(path, &base)?,
                role,
                corner: corner.to_string(),
                sha256: sha256_of(path)?,
            });
            Ok(())
        };
        for corner in &from.corners {
            for path in &corner.liberty {
                add(path, InputRole::Liberty, &corner.name)?;
            }
        }
        for path in &from.verilog {
            add(path, InputRole::Verilog, "")?;
        }
        for (path, role) in [
            (&from.sdf, InputRole::Sdf),
            (&from.spef, InputRole::Spef),
            (&from.sdc, InputRole::Sdc),
        ] {
            if let Some(path) = path {
                add(path, role, "")?;
            }
        }
        Ok(Some(Self {
            top: top.to_string(),
            inputs,
        }))
    }

    /// Read the record of an IR document. `None` if it has none.
    pub fn from_ir(ir: &timing_ir::TimingIR<'_>) -> Option<Self> {
        let record = ir.conversion()?;
        Some(Self {
            top: record.top()?.to_string(),
            inputs: record
                .inputs()?
                .iter()
                .map(|input| {
                    Some(InputFile {
                        path: PathBuf::from(input.path()?),
                        role: input.role(),
                        corner: input.corner().unwrap_or("").to_string(),
                        sha256: input.sha256()?.to_string(),
                    })
                })
                .collect::<Option<_>>()?,
        })
    }

    /// Find the inputs of the IR file at `ir_path`. Fails, naming every problem,
    /// if one is missing or isn't what the file was made from.
    pub fn check_inputs(&self, ir_path: &Path) -> Result<Inputs, String> {
        let base = ir_dir(ir_path)?;
        let mut found = Inputs::default();
        let mut problems = Vec::new();
        for input in &self.inputs {
            let path = base.join(&input.path);
            match sha256_of(&path) {
                Ok(hash) if hash == input.sha256 => {}
                Ok(_) => problems.push(format!("{} has changed", path.display())),
                Err(e) => problems.push(e),
            }
            match input.role {
                InputRole::Liberty => {
                    match found.corners.iter_mut().find(|c| c.name == input.corner) {
                        Some(corner) => corner.liberty.push(path),
                        None => found
                            .corners
                            .push(CornerSpec::named(&input.corner, vec![path])),
                    }
                }
                InputRole::Verilog => found.verilog.push(path),
                InputRole::Sdf => found.sdf = Some(path),
                InputRole::Spef => found.spef = Some(path),
                InputRole::Sdc => found.sdc = Some(path),
                other => problems.push(format!("{} has unknown role {other:?}", path.display())),
            }
        }
        if problems.is_empty() {
            Ok(found)
        } else {
            Err(problems.join("; "))
        }
    }
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let error = |e| format!("reading {}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(error)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(error)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// The directory that an IR file's relative inputs start from. If `path` is a
/// symlink to the file, that's where the file itself is.
fn ir_dir(path: &Path) -> Result<PathBuf, String> {
    // A new file can't be resolved, and isn't a symlink.
    canonical_dir(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
}

/// The directory holding `path`, without symlinks.
fn canonical_dir(path: &Path) -> Result<PathBuf, String> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    dir.canonicalize()
        .map_err(|e| format!("finding {}: {e}", dir.display()))
}

/// An absolute path as it is, and a relative one relative to `base`, so that a
/// tree holding both the inputs and the IR can move.
fn stored_path(path: &Path, base: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} isn't a file", path.display()))?;
    let target = canonical_dir(path)?.join(name);
    let shared = target
        .components()
        .zip(base.components())
        .take_while(|(a, b)| a == b)
        .count();
    let up = base.components().skip(shared).map(|_| Component::ParentDir);
    Ok(up.chain(target.components().skip(shared)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_stored_relative_to_the_ir_file() {
        let base = Path::new("src").canonicalize().unwrap();
        let stored = |path: &str| stored_path(Path::new(path), &base).unwrap();
        assert_eq!(stored("Cargo.toml"), Path::new("../Cargo.toml"));
        assert_eq!(stored("src/../src/lib.rs"), Path::new("lib.rs"));
        assert_eq!(stored("tcl/dump.tcl"), Path::new("../tcl/dump.tcl"));
        assert_eq!(stored("/pdk/a.lib"), Path::new("/pdk/a.lib"));
    }
}
