//! Where each copy lands, by the rules of `cp`. Pure: the caller classifies DEST, and DEST's
//! folder when DEST is missing, on whichever side DEST is.
//!
//! - An existing folder DEST takes every source inside it, under the source's own name.
//! - Otherwise DEST names the copy of its one source, and DEST's folder must exist. `-r a b`
//!   with `b` missing so creates `b`.
//! - A DEST ending in `/` or `/.` must be an existing folder.
//!
//! A source ending in `/` keeps its own name, so it copies the folder itself, as scp does.
use super::operand::usage;
use crate::contract::{Code, Failure, UsageKind};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    Directory,
    /// Something exists there and isn't a folder.
    NotDirectory,
    Missing,
}

/// One source as planning sees it.
#[derive(Clone, Copy, Debug)]
pub struct Root<'a> {
    pub name: &'a OsStr,
    pub directory: bool,
}

/// DEST, absolute, with what is there.
#[derive(Clone, Copy, Debug)]
pub struct Destination<'a> {
    pub path: &'a Path,
    pub kind: PathKind,
    /// What is at DEST's folder. The caller classifies it when `kind` is `Missing`.
    pub parent: Option<PathKind>,
}

/// Every copy lands in one existing folder, each under its own name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub parent: PathBuf,
    pub names: Vec<OsString>,
}

impl Plan {
    pub fn destination(&self, index: usize) -> PathBuf {
        self.parent.join(&self.names[index])
    }
}

pub fn plan(sources: &[Root<'_>], destination: &Destination<'_>) -> Result<Plan, Failure> {
    let path: PathBuf = destination.path.components().collect();
    if destination.kind == PathKind::Directory {
        let mut names: Vec<OsString> = Vec::with_capacity(sources.len());
        for source in sources {
            if names.iter().any(|name| name == source.name) {
                return Err(usage("<SOURCE>", UsageKind::ReservedName));
            }
            names.push(source.name.to_owned());
        }
        return Ok(Plan {
            parent: path,
            names,
        });
    }
    let not_a_directory = || Failure::new(Code::NotADirectory);
    let [source] = sources else {
        return Err(not_a_directory());
    };
    let bytes = destination.path.as_os_str().as_bytes();
    if bytes.ends_with(b"/")
        || bytes.ends_with(b"/.")
        || (destination.kind == PathKind::NotDirectory && source.directory)
    {
        return Err(not_a_directory());
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(not_a_directory());
    };
    if destination.kind == PathKind::Missing {
        match destination.parent {
            Some(PathKind::Directory) => {}
            Some(PathKind::NotDirectory) => return Err(not_a_directory()),
            Some(PathKind::Missing) | None => return Err(Failure::new(Code::ParentMissing)),
        }
    }
    Ok(Plan {
        parent: parent.to_path_buf(),
        names: vec![name.to_owned()],
    })
}

#[cfg(test)]
mod tests {
    use super::PathKind::{Directory as Dir, Missing, NotDirectory as File};
    use super::*;

    fn root(name: &str, directory: bool) -> Root<'_> {
        Root {
            name: OsStr::new(name),
            directory,
        }
    }

    #[test]
    fn cp_rules_choose_one_folder_and_each_copy_name() {
        let file = |name| root(name, false);
        let folder = |name| root(name, true);
        type Case<'a> = (
            &'a str,
            &'a [Root<'a>],
            &'a str,
            PathKind,
            Option<PathKind>,
            Result<(&'a str, &'a [&'a str]), Code>,
        );
        let cases: &[Case<'_>] = &[
            // An existing folder takes each source under its own name.
            (
                "into folder",
                &[file("a.png")],
                "/srv/p",
                Dir,
                None,
                Ok(("/srv/p", &["a.png"])),
            ),
            (
                "into folder/",
                &[file("a.png")],
                "/srv/p/",
                Dir,
                None,
                Ok(("/srv/p", &["a.png"])),
            ),
            (
                "several",
                &[file("a"), folder("b")],
                "/srv/p",
                Dir,
                None,
                Ok(("/srv/p", &["a", "b"])),
            ),
            (
                "folder in",
                &[folder("site")],
                "/srv",
                Dir,
                None,
                Ok(("/srv", &["site"])),
            ),
            // A missing DEST names the copy, in a folder that exists.
            (
                "rename",
                &[file("a.png")],
                "/srv/p/hero.png",
                Missing,
                Some(Dir),
                Ok(("/srv/p", &["hero.png"])),
            ),
            (
                "-r a b",
                &[folder("a")],
                "/srv/b",
                Missing,
                Some(Dir),
                Ok(("/srv", &["b"])),
            ),
            (
                "no parent",
                &[file("a")],
                "/srv/none/x",
                Missing,
                Some(Missing),
                Err(Code::ParentMissing),
            ),
            (
                "file parent",
                &[file("a")],
                "/srv/f/x",
                Missing,
                Some(File),
                Err(Code::NotADirectory),
            ),
            (
                "missing/",
                &[file("a")],
                "/srv/new/",
                Missing,
                Some(Dir),
                Err(Code::NotADirectory),
            ),
            (
                "several, missing",
                &[file("a"), file("b")],
                "/srv/new",
                Missing,
                Some(Dir),
                Err(Code::NotADirectory),
            ),
            // An existing file DEST is replaced by one file, or kept with -n by the transfer.
            (
                "over file",
                &[file("a")],
                "/srv/f.txt",
                File,
                None,
                Ok(("/srv", &["f.txt"])),
            ),
            (
                "over file/",
                &[file("a")],
                "/srv/f.txt/",
                File,
                None,
                Err(Code::NotADirectory),
            ),
            // Below a file nothing exists, so `f.txt/.` probes as missing. It still names a
            // folder, never `f.txt` itself.
            (
                "over file/.",
                &[file("a")],
                "/srv/f.txt/.",
                Missing,
                Some(Dir),
                Err(Code::NotADirectory),
            ),
            (
                "missing/.",
                &[file("a")],
                "/srv/new/.",
                Missing,
                Some(Dir),
                Err(Code::NotADirectory),
            ),
            (
                "into folder/.",
                &[file("a.png")],
                "/srv/p/.",
                Dir,
                None,
                Ok(("/srv/p", &["a.png"])),
            ),
            (
                "folder over file",
                &[folder("a")],
                "/srv/f.txt",
                File,
                None,
                Err(Code::NotADirectory),
            ),
            (
                "several over file",
                &[file("a"), file("b")],
                "/srv/f.txt",
                File,
                None,
                Err(Code::NotADirectory),
            ),
            (
                "dot path",
                &[file("a")],
                "/srv/./p/x",
                Missing,
                Some(Dir),
                Ok(("/srv/p", &["x"])),
            ),
        ];
        for (case, sources, path, kind, parent, expected) in cases {
            let planned = plan(
                sources,
                &Destination {
                    path: Path::new(path),
                    kind: *kind,
                    parent: *parent,
                },
            );
            let expected = expected.map(|(parent, names)| Plan {
                parent: parent.into(),
                names: names.iter().map(OsString::from).collect(),
            });
            assert_eq!(planned.map_err(|failure| failure.code), expected, "{case}");
        }
    }

    #[test]
    fn two_sources_with_one_name_are_refused_before_one_replaces_the_other() {
        let failure = plan(
            &[root("x", false), root("x", true)],
            &Destination {
                path: Path::new("/srv"),
                kind: Dir,
                parent: None,
            },
        )
        .unwrap_err();
        assert_eq!(failure, usage("<SOURCE>", UsageKind::ReservedName));
    }
}
