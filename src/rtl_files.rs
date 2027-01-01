// SPDX-FileCopyrightText: Copyright (c) 2026 ChipFlow
// SPDX-License-Identifier: Apache-2.0
//! The files of an RTL design: one file, or a file list, with the headers that they include.
//!
//! Yosys only sees copies of the files found here, and the synthesis cache covers them all.
//! So a file that this misses is an error from Yosys, never a stale netlist.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};

/// The files to copy for Yosys, and the arguments that name them.
#[derive(Debug, PartialEq, Hash)]
pub struct RtlFiles {
    /// The path of each copy, relative to Yosys's folder, and its contents.
    pub files: BTreeMap<String, Vec<u8>>,
    /// Arguments for `read_slang`, in order.
    pub args: Vec<String>,
    /// The listed sources, as paths of copies.
    pub sources: Vec<String>,
}

/// What a file list asks for. The paths are absolute, but keep any `..`, which the system
/// resolves through symbolic links.
#[derive(Debug, Default)]
struct FileList {
    sources: Vec<PathBuf>,
    include_dirs: Vec<PathBuf>,
    defines: Vec<String>,
    /// The lists being read, to find one that includes itself.
    open: Vec<PathBuf>,
}

/// Whether a design's path is a file list.
pub fn is_file_list(design: &Path) -> bool {
    design.extension().is_some_and(|ext| ext == "f")
}

impl RtlFiles {
    /// Read a design: an RTL file, or a list of them if its name ends in `.f`.
    pub fn read(design: &Path) -> Result<Self> {
        let design =
            std::path::absolute(design).with_context(|| format!("finding {}", design.display()))?;
        let mut list = FileList::default();
        if is_file_list(&design) {
            list.read(&design)?;
            if list.sources.is_empty() {
                bail!("{}: lists no RTL files", design.display());
            }
        } else {
            list.sources.push(design.clone());
        }
        list.collect(folder(&design))
    }
}

impl FileList {
    fn read(&mut self, path: &Path) -> Result<()> {
        let real = path
            .canonicalize()
            .with_context(|| format!("reading the file list {}", path.display()))?;
        if self.open.contains(&real) {
            bail!("{}: this file list includes itself", path.display());
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the file list {}", path.display()))?;
        self.open.push(real);
        let text = without_comments(text.trim_start_matches('\u{feff}'));
        for (number, line) in (1..).zip(text.lines()) {
            self.read_line(line, folder(path))
                .with_context(|| format!("{}:{number}", path.display()))?;
        }
        self.open.pop();
        Ok(())
    }

    fn read_line(&mut self, line: &str, folder: &Path) -> Result<()> {
        let mut words = words(line)?.into_iter();
        while let Some(word) = words.next() {
            // The value of an option like `-I`, which may be joined to it.
            let mut value = |option: &str| match &word[option.len()..] {
                "" => (words.next()).with_context(|| format!("{option} needs a value")),
                joined => Ok(joined.to_string()),
            };
            if let Some(dirs) = word.strip_prefix("+incdir+") {
                for dir in dirs.split('+').filter(|dir| !dir.is_empty()) {
                    self.include_dir(folder.join(dir))?;
                }
            } else if let Some(defines) = word.strip_prefix("+define+") {
                let defines = defines.split('+').filter(|define| !define.is_empty());
                defines.for_each(|define| self.define(define));
            } else if word.starts_with("-I") {
                let dir = value("-I")?;
                self.include_dir(folder.join(dir))?;
            } else if word.starts_with("-D") {
                let define = value("-D")?;
                self.define(&define);
            } else if word.starts_with("-F") {
                let list = value("-F")?;
                self.read(&folder.join(list))?;
            } else if word.starts_with(['-', '+']) {
                bail!(
                    "{word} isn't supported. A file list can have RTL files, +incdir+, -I, \
                     +define+, -D, and -F for another list"
                );
            } else {
                let source = folder.join(&word);
                if !source.is_file() {
                    bail!("there is no file {}", source.display());
                }
                self.sources.push(source);
            }
        }
        Ok(())
    }

    /// The last define of a name counts, as in other simulators. slang uses the first.
    fn define(&mut self, define: &str) {
        let name = |define: &str| define.split('=').next().map(str::to_string);
        self.defines.retain(|old| name(old) != name(define));
        self.defines.push(define.to_string());
    }

    fn include_dir(&mut self, dir: PathBuf) -> Result<()> {
        if !dir.is_dir() {
            bail!("there is no folder {}", dir.display());
        }
        self.include_dirs.push(dir);
        Ok(())
    }

    /// Find the included files, and name everything relative to the folder that holds it all.
    /// That's `home`, the design's own folder, unless something is outside it.
    fn collect(self, home: &Path) -> Result<RtlFiles> {
        // By the path that Yosys will open, where `..` only removes the folder before it.
        // With a symbolic link there, that's another path than the system's.
        let mut found: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
        let mut read = BTreeSet::new();
        let mut waiting = self.sources.clone();
        while let Some(path) = waiting.pop() {
            if !read.insert(path.clone()) {
                continue;
            }
            let contents =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            // Every file that a name could mean, so that Yosys makes the choice. A name with
            // no file may be in an unused branch, so Yosys reports that too.
            let names = included_names(&String::from_utf8_lossy(&contents))
                .with_context(|| path.display().to_string())?;
            for name in names {
                let dirs = std::iter::once(folder(&path));
                let dirs = dirs.chain(self.include_dirs.iter().map(PathBuf::as_path));
                waiting.extend(dirs.map(|dir| dir.join(&name)).filter(|p| p.is_file()));
            }
            let other = found.insert(without_dots(&path), contents);
            if other.is_some_and(|other| other != found[&without_dots(&path)]) {
                bail!(
                    "{} is another file than {}, because of a symbolic link. Please use a path \
                     without `..` after the link",
                    path.display(),
                    without_dots(&path).display()
                );
            }
        }

        let mut root = without_dots(home);
        for path in found
            .keys()
            .cloned()
            .chain(self.include_dirs.iter().map(|d| without_dots(d)))
        {
            while !path.starts_with(&root) {
                if !root.pop() {
                    bail!(
                        "{} and {} have no folder in common",
                        home.display(),
                        path.display()
                    );
                }
            }
        }
        let name = |path: &Path| -> Result<String> {
            let path = without_dots(path);
            let parts = path.strip_prefix(&root).expect("the root holds every path");
            let parts: Option<Vec<&str>> = parts.iter().map(|part| part.to_str()).collect();
            let name = parts
                .with_context(|| format!("{} isn't UTF-8", path.display()))?
                .join("/");
            if name.contains(['*', '?']) {
                bail!("{name}: slang would read the * or ? as a pattern. Please rename it");
            }
            Ok(if name.is_empty() {
                ".".to_string()
            } else {
                name
            })
        };

        let sources: Vec<String> = (self.sources.iter())
            .map(|p| name(p))
            .collect::<Result<_>>()?;
        let mut args = Vec::new();
        for dir in &self.include_dirs {
            // The second is for `<name>`, which other simulators also find with +incdir+.
            args.extend(["-I".to_string(), name(dir)?]);
            args.extend(["--isystem".to_string(), name(dir)?]);
        }
        for define in self.defines {
            args.extend(["-D".to_string(), define]);
        }
        args.extend(sources.iter().cloned());
        let files = (found.into_iter())
            .map(|(path, contents)| Ok((name(&path)?, contents)))
            .collect::<Result<_>>()?;
        Ok(RtlFiles {
            files,
            args,
            sources,
        })
    }
}

/// The folder of a full path to a file.
fn folder(path: &Path) -> &Path {
    path.parent().expect("a full path to a file has a folder")
}

/// An absolute path without `.` or `..`, each `..` taking away the folder before it.
fn without_dots(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                plain.pop();
            }
            Component::CurDir => {}
            part => plain.push(part),
        }
    }
    plain
}

/// The names in a file's `` `include "name" `` and `` `include <name> `` lines.
///
/// One made by a macro is an error. Yosys could find a file for it that we copied for
/// another reason, when the one it should have isn't there.
fn included_names(text: &str) -> Result<BTreeSet<String>> {
    let text = without_verilog_comments(text);
    let mut names = BTreeSet::new();
    for (at, word) in text.match_indices("`include") {
        let rest = &text[at + word.len()..];
        if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '$') {
            continue; // a macro such as `included
        }
        let rest = rest.trim_start();
        let end = match rest.chars().next() {
            Some('"') => '"',
            Some('<') => '>',
            _ => bail!(
                "line {}: `include needs a name in quotes. One made by a macro isn't supported",
                text[..at].matches('\n').count() + 1
            ),
        };
        if let Some(length) = rest[1..].find([end, '\n']) {
            names.insert(rest[1..][..length].to_string());
        }
    }
    Ok(names)
}

/// Verilog with a space for each comment. The lines stay as they were.
fn without_verilog_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some(_)) if in_string => {
                out.push(c);
                out.extend(chars.next());
                continue;
            }
            ('/', Some('/')) if !in_string => {
                while chars.next_if(|&c| c != '\n').is_some() {}
                out.push(' ');
                continue;
            }
            ('/', Some('*')) if !in_string => {
                chars.next();
                skip_block_comment(&mut chars, &mut out);
                continue;
            }
            // A string can't go over the end of a line, so a stray quote has no effect after it.
            ('"', _) => in_string = !in_string,
            ('\n', _) => in_string = false,
            _ => {}
        }
        out.push(c);
    }
    out
}

/// Go past the end of a `/*` comment, and keep a space and its line ends.
fn skip_block_comment(chars: &mut std::iter::Peekable<std::str::Chars>, out: &mut String) {
    out.push(' ');
    let mut last = ' ';
    for c in chars.by_ref() {
        if c == '\n' {
            out.push(c);
        }
        if last == '*' && c == '/' {
            break;
        }
        last = c;
    }
}

/// A file list with its comments replaced by spaces. The lines stay as they were.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut previous = '\n';
    let mut in_quotes = false;
    while let Some(c) = chars.next() {
        let starts_word = previous.is_whitespace();
        in_quotes ^= c == '"' && previous != '\\';
        previous = c;
        let next = chars.peek().copied();
        // `//` and `/*` can also be inside a path, as in `a//b` and `rtl/*`.
        if in_quotes || !starts_word {
            out.push(c);
        } else if c == '#' || c == '/' && next == Some('/') {
            while chars.next_if(|&c| c != '\n').is_some() {}
        } else if c == '/' && next == Some('*') {
            chars.next();
            skip_block_comment(&mut chars, &mut out);
            previous = ' ';
        } else {
            out.push(c);
        }
    }
    out
}

/// The words of a line, where quotes keep spaces together and `\"` is a quote itself.
fn words(line: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.next_if_eq(&'"').is_some() {
            word.get_or_insert_default().push('"');
        } else if c == '"' {
            in_quotes = !in_quotes;
            word.get_or_insert_default();
        } else if c.is_whitespace() && !in_quotes {
            words.extend(word.take());
        } else {
            word.get_or_insert_default().push(c);
        }
    }
    if in_quotes {
        bail!("a quote isn't closed");
    }
    words.extend(word);
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder_with(files: &[(&str, &str)]) -> tempdir::TempDir {
        let dir = tempdir::TempDir::new("rtl-files").unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn error(dir: &tempdir::TempDir, design: &str) -> String {
        format!(
            "{:#}",
            RtlFiles::read(&dir.path().join(design)).unwrap_err()
        )
    }

    #[test]
    fn a_list_names_its_files_folders_and_defines() {
        let dir = folder_with(&[
            (
                "chip.f",
                "// a comment\n+incdir+inc+more -I \"with space\"\n+define+A=1+B\n-DC=2 /* rtl/no.sv\n\
                 */ rtl/top.sv # another\n-F ip/ip.f\n",
            ),
            ("ip/ip.f", "ip.sv\n"),
            ("ip/ip.sv", ""),
            ("rtl/top.sv", "`include \"a.svh\"\n`include \"beside.svh\"\n// `include \"none.svh\"\n"),
            ("rtl/beside.svh", ""),
            ("inc/a.svh", "`include \"sub/b.svh\"\n"),
            ("more/a.svh", ""),
            ("with space/sub/b.svh", ""),
            ("inc/unused.svh", ""),
        ]);
        let read = RtlFiles::read(&dir.path().join("chip.f")).unwrap();
        assert_eq!(
            read.files.keys().collect::<Vec<_>>(),
            [
                "inc/a.svh",
                "ip/ip.sv",
                "more/a.svh",
                "rtl/beside.svh",
                "rtl/top.sv",
                "with space/sub/b.svh"
            ]
        );
        assert_eq!(
            read.args,
            [
                "-I",
                "inc",
                "--isystem",
                "inc",
                "-I",
                "more",
                "--isystem",
                "more",
                "-I",
                "with space",
                "--isystem",
                "with space",
                "-D",
                "A=1",
                "-D",
                "B",
                "-D",
                "C=2",
                "rtl/top.sv",
                "ip/ip.sv"
            ]
        );
    }

    #[test]
    fn files_outside_the_lists_folder_are_named_from_the_folder_they_share() {
        let dir = folder_with(&[("sim/chip.f", "../rtl/top.sv"), ("rtl/top.sv", "")]);
        let read = RtlFiles::read(&dir.path().join("sim/chip.f")).unwrap();
        assert_eq!(read.sources, ["rtl/top.sv"]);
    }

    #[test]
    fn one_file_brings_the_headers_beside_it() {
        let dir = folder_with(&[("top.v", "`include \"defs.vh\"\n"), ("defs.vh", "")]);
        let read = RtlFiles::read(&dir.path().join("top.v")).unwrap();
        assert_eq!(read.args, ["top.v"]);
        assert_eq!(read.files.len(), 2);
    }

    #[test]
    fn a_wrong_line_is_an_error_that_says_where() {
        let dir = folder_with(&[
            ("missing.f", "\nrtl/none.sv"),
            ("option.f", "/* two\nlines */\n-y lib"),
            ("loop.f", "-F loop.f"),
            ("empty.f", "// nothing"),
            ("value.f", "-I"),
        ]);
        for (list, place, what) in [
            ("missing.f", "missing.f:2", "no file"),
            ("option.f", "option.f:3", "-y isn't supported"),
            ("loop.f", "loop.f:1", "includes itself"),
            ("empty.f", "empty.f", "no RTL files"),
            ("value.f", "value.f:1", "-I needs a value"),
        ] {
            let error = error(&dir, list);
            assert!(error.contains(place) && error.contains(what), "{error}");
        }
    }
    #[test]
    fn defines_keep_their_quotes_and_the_last_counts() {
        let list = "+define+S=\\\"hi\\\"+K=1\n-D K=2\n-D \"T=\\\"a // b\\\"\"\ntop.v\n";
        let dir = folder_with(&[("chip.f", list), ("top.v", "")]);
        let read = RtlFiles::read(&dir.path().join("chip.f")).unwrap();
        assert_eq!(
            read.args,
            ["-D", "S=\"hi\"", "-D", "K=2", "-D", "T=\"a // b\"", "top.v"]
        );
    }

    #[test]
    fn includes_are_found_around_comments() {
        let names = |text| included_names(text).map(Vec::from_iter);
        assert_eq!(
            names(
                "`include /* c */ \"a\"\n// `include `X\n/* `include `Y\n*/`include <b>\n`included"
            )
            .unwrap(),
            ["a", "b"]
        );
        assert_eq!(names("\"//\" `include \"c\"").unwrap(), ["c"]);
        let error = names("\n`include `HEADER").unwrap_err().to_string();
        assert!(error.contains("line 2"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_header_is_found_through_a_linked_folder() {
        let dir = folder_with(&[
            ("real/rtl/top.v", "`include \"../inc/x.vh\"\n"),
            ("real/inc/x.vh", "real"),
        ]);
        std::os::unix::fs::symlink("real/rtl", dir.path().join("rtl")).unwrap();
        let read = RtlFiles::read(&dir.path().join("rtl/top.v")).unwrap();
        assert_eq!(read.files["inc/x.vh"], b"real");
    }
}
