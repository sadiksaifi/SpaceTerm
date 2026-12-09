//! Patterns in paths on the selected machine, matched there by listing one folder at a time.
//!
//! A component holding an unescaped `*`, `?` or `[...]` is a pattern; `\` escapes one of these.
//! A name starting with `.` matches only a pattern that starts with `.`. Components after the
//! first pattern must exist, as a shell's would. Matches come back in byte order. No match is
//! `not_found`, and a truncated listing is `limit_reached`, since its matches are incomplete.
use super::backend::Listing;
use crate::contract::{Code, Failure};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Whether `path` holds a pattern, so [`expand`] lists folders for it.
pub fn is_pattern(path: &Path) -> bool {
    components(path).any(|component| matches!(component, Component::Pattern(_)))
}

/// The paths `path`, absolute, matches. `list` reads one folder on the machine.
pub fn expand(
    path: &Path,
    list: &mut dyn FnMut(&Path) -> Result<Listing, Failure>,
) -> Result<Vec<PathBuf>, Failure> {
    let parts: Vec<_> = components(path).collect();
    let mut current = vec![PathBuf::from("/")];
    let mut matched = false;
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        if let (Component::Literal(name), false) = (part, matched) {
            current.iter_mut().for_each(|path| path.push(name));
            continue;
        }
        let mut next = Vec::new();
        for folder in &current {
            let listing = match list(folder) {
                Ok(listing) => listing,
                // A folder a pattern matched may be unreadable. It matches nothing, as in a shell.
                Err(_) if matched => continue,
                Err(failure) => return Err(failure),
            };
            if listing.truncated {
                return Err(Failure::new(Code::LimitReached));
            }
            let mut names: Vec<_> = listing
                .entries
                .iter()
                .filter(|entry| last || entry.directory)
                .filter(|entry| entry.name != "." && entry.name != "..")
                .filter(|entry| match part {
                    Component::Literal(name) => OsStr::new(&entry.name) == name,
                    Component::Pattern(pattern) => pattern.matches(&entry.name),
                })
                .map(|entry| entry.name.as_str())
                .collect();
            names.sort_unstable();
            next.extend(names.into_iter().map(|name| folder.join(name)));
        }
        current = next;
        matched = true;
    }
    if current.is_empty() {
        return Err(Failure::new(Code::NotFound));
    }
    Ok(current)
}

enum Component {
    Literal(OsString),
    Pattern(Pattern),
}

fn components(path: &Path) -> impl Iterator<Item = Component> + '_ {
    path.as_os_str()
        .as_bytes()
        .split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty() && *part != b".")
        .map(|part| match std::str::from_utf8(part) {
            Ok(text) => Pattern::parse(text),
            Err(_) => Component::Literal(OsStr::from_bytes(part).to_owned()),
        })
}

#[derive(Debug)]
enum Token {
    Char(char),
    Any,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

struct Pattern(Vec<Token>);

impl Pattern {
    fn parse(text: &str) -> Component {
        let chars: Vec<char> = text.chars().collect();
        let mut tokens = Vec::new();
        let mut index = 0;
        while index < chars.len() {
            let token = match chars[index] {
                '\\' if index + 1 < chars.len() => {
                    index += 1;
                    Token::Char(chars[index])
                }
                '*' => Token::Star,
                '?' => Token::Any,
                '[' => match class(&chars[index + 1..]) {
                    Some((token, used)) => {
                        index += used;
                        token
                    }
                    None => Token::Char('['),
                },
                other => Token::Char(other),
            };
            tokens.push(token);
            index += 1;
        }
        if tokens.iter().all(|token| matches!(token, Token::Char(_))) {
            return Component::Literal(
                tokens
                    .iter()
                    .map(|token| match token {
                        Token::Char(c) => *c,
                        _ => unreachable!(),
                    })
                    .collect::<String>()
                    .into(),
            );
        }
        Component::Pattern(Self(tokens))
    }

    fn matches(&self, name: &str) -> bool {
        if name.starts_with('.') && !matches!(self.0.first(), Some(Token::Char('.'))) {
            return false;
        }
        let name: Vec<char> = name.chars().collect();
        matches_at(&self.0, &name)
    }
}

/// The class after a `[`, and how many characters it used including its `]`.
fn class(chars: &[char]) -> Option<(Token, usize)> {
    let negated = matches!(chars.first(), Some('!' | '^'));
    let mut index = usize::from(negated);
    let mut ranges = Vec::new();
    // A `]` first is a member.
    let mut first = true;
    while index < chars.len() {
        let low = chars[index];
        if low == ']' && !first {
            return Some((Token::Class { negated, ranges }, index + 1));
        }
        first = false;
        if index + 2 < chars.len() && chars[index + 1] == '-' && chars[index + 2] != ']' {
            ranges.push((low, chars[index + 2]));
            index += 3;
        } else {
            ranges.push((low, low));
            index += 1;
        }
    }
    None
}

fn matches_at(tokens: &[Token], name: &[char]) -> bool {
    match tokens.split_first() {
        None => name.is_empty(),
        Some((Token::Star, rest)) => (0..=name.len()).any(|skip| matches_at(rest, &name[skip..])),
        Some((token, rest)) => {
            let Some((&c, name)) = name.split_first() else {
                return false;
            };
            let one = match token {
                Token::Char(expected) => c == *expected,
                Token::Any => true,
                Token::Class { negated, ranges } => {
                    ranges.iter().any(|&(low, high)| low <= c && c <= high) != *negated
                }
                Token::Star => unreachable!(),
            };
            one && matches_at(rest, name)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::backend::Entry;
    use std::collections::BTreeMap;

    /// A machine's folders: each path maps to its entries, `/` marking a folder.
    fn machine(
        tree: &[(&str, &[&str])],
        truncated: &[&str],
    ) -> impl FnMut(&Path) -> Result<Listing, Failure> {
        let tree: BTreeMap<PathBuf, Vec<Entry>> = tree
            .iter()
            .map(|(folder, entries)| {
                let entries = entries
                    .iter()
                    .map(|entry| Entry {
                        name: entry.trim_end_matches('/').into(),
                        directory: entry.ends_with('/'),
                    })
                    .collect();
                (PathBuf::from(folder), entries)
            })
            .collect();
        let truncated: Vec<PathBuf> = truncated.iter().map(PathBuf::from).collect();
        move |folder| match tree.get(folder) {
            Some(entries) => Ok(Listing {
                entries: entries.clone(),
                truncated: truncated.iter().any(|path| path == folder),
            }),
            None => Err(Failure::new(Code::NotFound)),
        }
    }

    #[test]
    fn patterns_match_one_folder_at_a_time() {
        let tree: &[(&str, &[&str])] = &[
            ("/", &["srv/"]),
            ("/srv", &["a/", "b/", "c.txt", ".hidden/"]),
            ("/srv/a", &["x.log", "y.log", ".z.log", "logs/", "notes.md"]),
            ("/srv/b", &["x.log", "logs/"]),
            ("/srv/a/logs", &["1.txt"]),
            ("/srv/b/logs", &["2.txt"]),
            ("/srv/.hidden", &["x.log"]),
        ];
        for (pattern, expected) in [
            ("/srv/a/*.log", Ok(&["/srv/a/x.log", "/srv/a/y.log"][..])),
            ("/srv/a/.*.log", Ok(&["/srv/a/.z.log"])),
            ("/srv/*/x.log", Ok(&["/srv/a/x.log", "/srv/b/x.log"])),
            (
                "/srv/*/logs/*",
                Ok(&["/srv/a/logs/1.txt", "/srv/b/logs/2.txt"]),
            ),
            ("/srv/?", Ok(&["/srv/a", "/srv/b"])),
            ("/srv/[!a]", Ok(&["/srv/b"])),
            ("/srv/a/[x-y].log", Ok(&["/srv/a/x.log", "/srv/a/y.log"])),
            ("/srv/a/notes.md/*", Err(Code::NotFound)),
            ("/srv/*/notes.md", Ok(&["/srv/a/notes.md"])),
            ("/srv/c.txt/../*", Err(Code::NotFound)),
            ("/srv/*.png", Err(Code::NotFound)),
            ("/missing/*", Err(Code::NotFound)),
        ] {
            let mut list = machine(tree, &[]);
            let expanded = expand(Path::new(pattern), &mut list).map_err(|f| f.code);
            let expected = expected.map(|paths| paths.iter().map(PathBuf::from).collect());
            assert_eq!(expanded, expected, "{pattern}");
        }
    }

    #[test]
    fn escapes_and_unclosed_brackets_are_literal() {
        assert!(!is_pattern(Path::new("/srv/a\\*b")));
        assert!(!is_pattern(Path::new("/srv/[draft")));
        assert!(is_pattern(Path::new("/srv/[]]x")));
        let tree: &[(&str, &[&str])] = &[("/srv", &["a*b", "axb", "]x"])];
        let mut list = machine(tree, &[]);
        assert_eq!(
            expand(Path::new("/srv/a\\*b"), &mut list).unwrap(),
            [PathBuf::from("/srv/a*b")]
        );
        assert_eq!(
            expand(Path::new("/srv/[]]x"), &mut list).unwrap(),
            [PathBuf::from("/srv/]x")]
        );
    }

    #[test]
    fn a_truncated_listing_is_a_limit_not_a_partial_match() {
        let tree: &[(&str, &[&str])] = &[("/srv", &["a.log"])];
        let mut list = machine(tree, &["/srv"]);
        let failure = expand(Path::new("/srv/*.log"), &mut list).unwrap_err();
        assert_eq!(failure.code, Code::LimitReached);
    }
}
