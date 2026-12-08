//! The operands of `spaceterm cp`, validated before any effect.
//!
//! A leading `:` marks a path on the selected machine. Every SOURCE sits on one side and DEST on
//! the other. Paths on the machine are absolute or start with `~/` on every route, `local`
//! included, because the CLI's working directory means nothing there. Local sources are checked
//! with reads that change nothing. Failures name the argument, never the value.
use crate::args::CpArgs;
use crate::contract::{Code, Details, Failure, UsageDetails, UsageKind};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const SOURCE: &str = "<SOURCE>";
const DEST: &str = "<DEST>";

/// A path on the selected machine: absolute, or below its account's home with `~/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachinePath(PathBuf);

impl MachinePath {
    fn parse(text: &OsStr) -> Option<Self> {
        let bytes = text.as_bytes();
        (bytes.starts_with(b"/") || bytes.starts_with(b"~/")).then(|| Self(PathBuf::from(text)))
    }

    /// Whether [`Self::expand`] needs the home directory.
    pub fn needs_home(&self) -> bool {
        self.0.as_os_str().as_bytes().starts_with(b"~/")
    }

    /// The absolute path, with `~/` replaced by `home`. A trailing `/` stays.
    pub fn expand(&self, home: &Path) -> PathBuf {
        match self.0.as_os_str().as_bytes().strip_prefix(b"~/") {
            Some(rest) => {
                let mut path = home.as_os_str().to_owned();
                if !path.as_bytes().ends_with(b"/") {
                    path.push("/");
                }
                path.push(OsStr::from_bytes(rest));
                PathBuf::from(path)
            }
            None => self.0.clone(),
        }
    }
}

/// What `-n` asks for when a destination entry exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfExists {
    Replace,
    /// Keep it and report it as skipped, as BSD `cp -n` does.
    Refuse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub recursive: bool,
    pub if_exists: IfExists,
}

/// A local source that exists. Symlinks are followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSource {
    /// As given, for the result.
    pub path: PathBuf,
    /// Below the working directory when given relative.
    pub absolute: PathBuf,
    /// The name its copy takes inside a destination folder.
    pub name: OsString,
    pub directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    pub sources: Vec<LocalSource>,
    pub destination: MachinePath,
    pub options: Options,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    /// May hold patterns, which match on the machine.
    pub sources: Vec<MachinePath>,
    /// Absolute, keeping a trailing `/`.
    pub destination: PathBuf,
    pub options: Options,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Upload(Upload),
    Download(Download),
}

enum Operand<'a> {
    Local(&'a OsStr),
    Machine(&'a OsStr),
}

impl<'a> Operand<'a> {
    fn of(text: &'a OsStr) -> Self {
        match text.as_bytes().strip_prefix(b":") {
            Some(rest) => Self::Machine(OsStr::from_bytes(rest)),
            None => Self::Local(text),
        }
    }
}

pub(crate) fn usage(argument: &str, kind: UsageKind) -> Failure {
    Failure::with(
        Code::InvalidArguments,
        Details::Usage(UsageDetails {
            argument: Some(argument.into()),
            kind,
        }),
    )
}

/// Validates the operands. Relative local paths start at `cwd`.
pub fn parse(args: &CpArgs, cwd: &Path) -> Result<Request, Failure> {
    let options = Options {
        recursive: args.recursive,
        if_exists: if args.no_clobber {
            IfExists::Refuse
        } else {
            IfExists::Replace
        },
    };
    for (operand, argument) in args
        .sources
        .iter()
        .map(|source| (source, SOURCE))
        .chain([(&args.destination, DEST)])
    {
        let bytes = operand.as_bytes();
        if bytes.is_empty() || bytes.contains(&0) {
            return Err(usage(argument, UsageKind::InvalidValue));
        }
    }
    let sources: Vec<_> = args.sources.iter().map(|s| Operand::of(s)).collect();
    let remote_sources = sources
        .iter()
        .filter(|source| matches!(source, Operand::Machine(_)))
        .count();
    match Operand::of(&args.destination) {
        Operand::Machine(destination) => {
            if remote_sources > 0 {
                return Err(usage(SOURCE, UsageKind::BothMachineSides));
            }
            let destination =
                MachinePath::parse(destination).ok_or(usage(DEST, UsageKind::RelativePath))?;
            let sources = args
                .sources
                .iter()
                .map(|source| local_source(Path::new(source), cwd, options.recursive))
                .collect::<Result<_, _>>()?;
            Ok(Request::Upload(Upload {
                sources,
                destination,
                options,
            }))
        }
        Operand::Local(destination) => {
            if remote_sources == 0 {
                return Err(Failure::with(
                    Code::InvalidArguments,
                    Details::Usage(UsageDetails {
                        argument: None,
                        kind: UsageKind::NoMachineSide,
                    }),
                ));
            }
            if remote_sources < sources.len() {
                return Err(usage(SOURCE, UsageKind::MixedSources));
            }
            let sources = sources
                .into_iter()
                .map(|source| match source {
                    Operand::Machine(path) => MachinePath::parse(path),
                    Operand::Local(_) => None,
                })
                .collect::<Option<_>>()
                .ok_or(usage(SOURCE, UsageKind::RelativePath))?;
            Ok(Request::Download(Download {
                sources,
                destination: absolute(Path::new(destination), cwd),
                options,
            }))
        }
    }
}

/// `path` below `cwd` when relative. A trailing `/` stays.
fn absolute(path: &Path, cwd: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    let mut joined = cwd.as_os_str().to_owned();
    if !joined.as_bytes().ends_with(b"/") {
        joined.push("/");
    }
    joined.push(path.as_os_str());
    PathBuf::from(joined)
}

fn local_source(path: &Path, cwd: &Path, recursive: bool) -> Result<LocalSource, Failure> {
    let absolute = absolute(path, cwd);
    let metadata = std::fs::metadata(&absolute).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => Failure::new(Code::NotPermitted),
        _ => Failure::new(Code::NotFound),
    })?;
    if metadata.is_dir() && !recursive {
        return Err(usage(SOURCE, UsageKind::FolderWithoutRecursive));
    }
    // `.` and `..` name the folder they resolve to.
    let name = match absolute.file_name() {
        Some(name) => name.to_owned(),
        None => std::fs::canonicalize(&absolute)
            .ok()
            .and_then(|path| path.file_name().map(OsStr::to_owned))
            .ok_or(usage(SOURCE, UsageKind::InvalidValue))?,
    };
    Ok(LocalSource {
        path: path.to_path_buf(),
        absolute,
        name,
        directory: metadata.is_dir(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::TestDir;
    use clap::Parser;

    fn args(paths: &[&str]) -> CpArgs {
        let cli = crate::args::Cli::try_parse_from(
            ["spaceterm", "cp"].into_iter().chain(paths.iter().copied()),
        )
        .unwrap();
        match cli.command {
            crate::args::Command::Cp(args) => args,
            _ => unreachable!(),
        }
    }

    fn fixture() -> TestDir {
        let dir = TestDir::new("operand");
        std::fs::write(dir.path().join("a.png"), b"a").unwrap();
        std::fs::write(dir.path().join(":colon"), b"c").unwrap();
        std::fs::create_dir(dir.path().join("assets")).unwrap();
        dir
    }

    fn kind(failure: &Failure) -> Option<UsageKind> {
        match &failure.details {
            Details::Usage(usage) => Some(usage.kind),
            _ => None,
        }
    }

    #[test]
    fn refusals_come_before_any_effect_and_never_echo_the_value() {
        let dir = fixture();
        for (paths, code, usage) in [
            (
                &["a.png", "b"][..],
                Code::InvalidArguments,
                Some(UsageKind::NoMachineSide),
            ),
            (
                &[":/a", ":/b"],
                Code::InvalidArguments,
                Some(UsageKind::BothMachineSides),
            ),
            (
                &["a.png", ":/a", ":/b"],
                Code::InvalidArguments,
                Some(UsageKind::BothMachineSides),
            ),
            (
                &["a.png", ":/a", "out"],
                Code::InvalidArguments,
                Some(UsageKind::MixedSources),
            ),
            (
                &["a.png", ":relative/x"],
                Code::InvalidArguments,
                Some(UsageKind::RelativePath),
            ),
            (
                &["a.png", ":~"],
                Code::InvalidArguments,
                Some(UsageKind::RelativePath),
            ),
            (
                &["a.png", ":"],
                Code::InvalidArguments,
                Some(UsageKind::RelativePath),
            ),
            (
                &["a.png", ":~other/x"],
                Code::InvalidArguments,
                Some(UsageKind::RelativePath),
            ),
            (
                &[":secret-relative", "."],
                Code::InvalidArguments,
                Some(UsageKind::RelativePath),
            ),
            (
                &["assets", ":/srv"],
                Code::InvalidArguments,
                Some(UsageKind::FolderWithoutRecursive),
            ),
            (
                &["", ":/srv"],
                Code::InvalidArguments,
                Some(UsageKind::InvalidValue),
            ),
            (&["secret-missing", ":/srv"], Code::NotFound, None),
            (&["a.png/", ":/srv"], Code::NotFound, None),
            (
                &[":colon", ":/srv"],
                Code::InvalidArguments,
                Some(UsageKind::BothMachineSides),
            ),
        ] {
            let failure = parse(&args(paths), dir.path()).unwrap_err();
            assert_eq!((failure.code, kind(&failure)), (code, usage), "{paths:?}");
            let body = serde_json::to_string(&crate::contract::ErrorBody::from(failure)).unwrap();
            assert!(
                !body.contains("secret") && !body.contains("relative/x"),
                "{body}"
            );
        }
    }

    #[test]
    fn operands_take_their_side_from_a_leading_colon() {
        let dir = fixture();
        let request = parse(
            &args(&["-r", "a.png", "./:colon", "assets/", ":~/in/"]),
            dir.path(),
        );
        let Ok(Request::Upload(upload)) = request else {
            panic!("{request:?}");
        };
        let names: Vec<_> = upload
            .sources
            .iter()
            .map(|s| (s.name.clone(), s.directory))
            .collect();
        assert_eq!(
            names,
            [
                ("a.png".into(), false),
                (":colon".into(), false),
                ("assets".into(), true)
            ]
        );
        assert_eq!(
            upload.destination.expand(Path::new("/home/me")),
            Path::new("/home/me/in/")
        );
        assert_eq!(upload.options.if_exists, IfExists::Replace);

        let request = parse(
            &args(&["-n", ":/var/log/*.log", ":~/x", "out/"]),
            dir.path(),
        );
        let Ok(Request::Download(download)) = request else {
            panic!("{request:?}");
        };
        assert_eq!(download.sources.len(), 2);
        assert_eq!(download.destination, dir.path().join("out/"));
        assert!(download.destination.as_os_str().as_bytes().ends_with(b"/"));
        assert_eq!(download.options.if_exists, IfExists::Refuse);
    }

    #[test]
    fn a_dot_source_takes_the_name_of_its_folder() {
        let dir = fixture();
        let assets = dir.path().join("assets");
        let Ok(Request::Upload(upload)) = parse(&args(&["-r", ".", ":/srv"]), &assets) else {
            panic!();
        };
        assert_eq!(upload.sources[0].name, "assets");
    }
}
