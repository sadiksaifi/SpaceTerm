//! Explicit local path spelling policy, independent of the running host.
use std::path::Path;

const SEPARATOR: char = '/';

pub fn is_absolute(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().starts_with(b"/")
}

/// URI slashes belong to the file protocol. A path that starts with two could name an authority.
pub fn decode_uri_path(decoded: String) -> Option<String> {
    (!decoded.starts_with("//")).then_some(decoded)
}

/// OSC 7 retains repeated separators, matching reported directory spelling.
pub fn decode_directory_uri_path(decoded: String) -> Option<String> {
    is_absolute(Path::new(&decoded)).then_some(decoded)
}

pub fn directory_basename(path: &str) -> Option<String> {
    path.trim_end_matches(SEPARATOR)
        .rsplit(SEPARATOR)
        .next()
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

pub fn file_url(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut url = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
            || byte == SEPARATOR as u8
        {
            url.push(char::from(byte));
        } else {
            url.push('%');
            url.push(char::from(HEX[usize::from(byte >> 4)]));
            url.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    url
}
