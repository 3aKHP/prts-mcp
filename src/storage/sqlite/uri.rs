//! File URIs for SQLite's read-only immutable mode.
use std::ffi::OsStr;
use std::path::{Component, Path, Prefix};

const INVALID_PATH: &str = "invalid database file path";

pub(super) fn immutable(path: &Path) -> Result<String, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let mut parts = absolute.components();
    let prefix = match parts.next() {
        Some(Component::RootDir) => None,
        Some(Component::Prefix(p)) => Some(p.kind()),
        _ => return Err(INVALID_PATH.into()),
    };
    format_uri(
        prefix,
        parts
            .filter(|p| *p != Component::RootDir)
            .map(|p| p.as_os_str()),
    )
}

// Keep Windows drive letters and UNC authorities separate from path segments.
fn format_uri<'a>(
    prefix: Option<Prefix<'_>>,
    parts: impl Iterator<Item = &'a OsStr>,
) -> Result<String, String> {
    let mut uri = String::from("file://");
    let mut needs_slash = true;
    match prefix {
        None => (),
        Some(Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) => {
            uri.push('/');
            uri.push(char::from(drive));
            uri.push(':');
        }
        Some(Prefix::UNC(host, share) | Prefix::VerbatimUNC(host, share)) => {
            let host = host.to_str().ok_or(INVALID_PATH)?;
            if host.is_empty()
                || host
                    .bytes()
                    .any(|c| c <= b' ' || b"#%/:<>?@[\\]^|".contains(&c))
            {
                return Err(INVALID_PATH.into());
            }
            uri.push_str(&host.to_ascii_lowercase());
            push_segment(&mut uri, share.to_str().ok_or(INVALID_PATH)?.as_bytes());
            needs_slash = false;
        }
        _ => return Err(INVALID_PATH.into()),
    }
    for part in parts {
        let bytes = if prefix.is_some() {
            part.to_str().ok_or(INVALID_PATH)?.as_bytes()
        } else {
            // Unix filenames can contain non-UTF-8 bytes.
            part.as_encoded_bytes()
        };
        push_segment(&mut uri, bytes);
        needs_slash = false;
    }
    if needs_slash {
        uri.push('/');
    }
    uri.push_str("?immutable=1");
    Ok(uri)
}

fn push_segment(uri: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    uri.push('/');
    for &byte in bytes {
        if !byte.is_ascii_graphic() || b"\"#%/<>?\\`{}".contains(&byte) {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(byte >> 4)]));
            uri.push(char::from(HEX[usize::from(byte & 15)]));
        } else {
            uri.push(char::from(byte));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_drive_and_unc_paths() {
        let parts = [OsStr::new("game data"), OsStr::new("图#%.sqlite")];
        for drive in [Prefix::Disk(b'C'), Prefix::VerbatimDisk(b'C')] {
            assert_eq!(
                format_uri(Some(drive), parts.into_iter()).unwrap(),
                "file:///C:/game%20data/%E5%9B%BE%23%25.sqlite?immutable=1"
            );
        }
        let server = OsStr::new("SERVER");
        let share = OsStr::new("share name");
        for unc in [
            Prefix::UNC(server, share),
            Prefix::VerbatimUNC(server, share),
        ] {
            assert_eq!(
                format_uri(Some(unc), parts.into_iter()).unwrap(),
                "file://server/share%20name/game%20data/%E5%9B%BE%23%25.sqlite?immutable=1"
            );
        }
        assert!(format_uri(Some(Prefix::DeviceNS(server)), parts.into_iter()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn native_drive_path() {
        assert_eq!(
            immutable(Path::new(r"C:\game data\file#.sqlite")).unwrap(),
            "file:///C:/game%20data/file%23.sqlite?immutable=1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_filename_bytes_are_escaped_without_loss() {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(OsStr::from_bytes(b"/tmp/\xff \\%23#?mode=rw\n"));
        assert_eq!(
            immutable(path).unwrap(),
            "file:///tmp/%FF%20%5C%2523%23%3Fmode=rw%0A?immutable=1"
        );
    }
}
