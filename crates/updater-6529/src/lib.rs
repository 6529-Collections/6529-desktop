//! Each application checks its own signed release list and decides when it
//! can restart. These checks bind the bytes on disk to that decision.
#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};

#[cfg(all(target_os = "linux", feature = "appimage"))]
pub mod appimage;

/// Count and hash the bytes from the reader's current position.
pub fn measure(mut reader: impl Read) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = match reader.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            return Ok((total, format!("{:x}", hasher.finalize())));
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
}

/// Take the size and lowercase SHA-256 from the same entry in a verified list.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Artifact<'a> {
    pub size: u64,
    pub sha256: &'a str,
}

impl Artifact<'_> {
    /// A short file, appended data or a different digest fails the check.
    pub fn matches(self, reader: impl Read) -> io::Result<bool> {
        let (n, digest) = measure(reader.take(self.size.saturating_add(1)))?;
        Ok(n != 0 && n == self.size && digest == self.sha256)
    }

    /// Write a fresh file, then read it back. The caller owns the destination
    /// and decides when it can replace the running program.
    pub fn stage(self, from: impl Read, mut to: &std::fs::File) -> io::Result<bool> {
        use std::io::Seek;
        if self.size == 0 || to.metadata()?.len() != 0 || to.stream_position()? != 0 {
            return Ok(false);
        }
        let mut input = from.take(self.size);
        if io::copy(&mut input, &mut to)? != self.size || from_has_more(input.into_inner())? {
            return Ok(false);
        }
        to.flush()?;
        to.sync_all()?;
        to.rewind()?;
        self.matches(to)
    }
}

fn from_has_more(mut reader: impl Read) -> io::Result<bool> {
    let mut extra = [0; 1];
    match reader.read_exact(&mut extra) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// Pick exactly one installer. Two entries with the same name are ambiguous.
pub fn unique<T>(items: impl IntoIterator<Item = T>, matches: impl FnMut(&T) -> bool) -> Option<T> {
    let mut candidates = items.into_iter().filter(matches);
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

/// The identity reported by dpkg-deb for one file. The calling product
/// supplies its package name, CPU architecture and Debian version.
#[derive(Debug, PartialEq, Eq)]
pub struct Debian<'a> {
    pub package: &'a str,
    pub architecture: &'a str,
    pub version: &'a str,
}

impl<'a> Debian<'a> {
    pub fn parse(fields: &'a str) -> Option<Self> {
        let field = |name: &str| {
            let values = fields.lines().filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            });
            unique(values, |_| true).filter(|value| !value.is_empty())
        };
        Some(Self {
            package: field("Package")?,
            architecture: field("Architecture")?,
            version: field("Version")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_length_and_digest() {
        let artifact = Artifact {
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        assert!(artifact.matches("abc".as_bytes()).unwrap());
        for altered in ["", "ab", "abd", "abcd"] {
            assert!(!artifact.matches(altered.as_bytes()).unwrap());
        }
        assert!(Artifact {
            size: 0,
            sha256: &measure(&[][..]).unwrap().1
        }
        .matches(&[][..])
        .is_ok_and(|ok| !ok));
    }

    #[test]
    fn a_duplicate_never_selects_the_first_package() {
        assert_eq!(unique([1, 2, 3], |v| *v == 2), Some(2));
        assert_eq!(unique([1, 2, 2], |v| *v == 2), None);
        assert_eq!(unique([1, 3], |v| *v == 2), None);
    }

    #[test]
    fn debian_requires_each_field_once() {
        let control = "Version: 1:0.1.0~rc.12\nPackage: example\nArchitecture: arm64\n";
        assert_eq!(
            Debian::parse(control),
            Some(Debian {
                package: "example",
                architecture: "arm64",
                version: "1:0.1.0~rc.12"
            })
        );
        assert!(Debian::parse(&format!("{control}package: example\n")).is_none());
        assert!(Debian::parse("Package: example\nArchitecture: x86_64").is_none());
    }
}
