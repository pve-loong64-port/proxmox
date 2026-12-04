mod release_file;
use anyhow::{Error, bail, format_err};
pub use release_file::{CompressionType, FileReference, FileReferenceType, ReleaseFile};
use rfc822_like::de::Deserializer;
use serde::de::DeserializeOwned;

mod packages_file;
pub use packages_file::PackagesFile;

mod sources_file;
pub use sources_file::SourcesFile;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct CheckSums {
    pub md5: Option<[u8; 16]>,
    pub sha1: Option<[u8; 20]>,
    pub sha256: Option<[u8; 32]>,
    pub sha512: Option<[u8; 64]>,
}

macro_rules! assert_hash_equality {
    ($l:expr, $r:expr) => {{
        if $l != $r {
            bail!("hash mismatch: {} != {}", hex::encode($l), hex::encode($r));
        }
    }};
}

impl CheckSums {
    pub fn is_secure(&self) -> bool {
        self.sha256.is_some() || self.sha512.is_some()
    }

    pub fn verify(&self, input: &[u8]) -> Result<(), Error> {
        if !self.is_secure() {
            bail!("No SHA256/SHA512 checksum specified.");
        }

        if let Some(expected) = self.sha512 {
            let digest = openssl::sha::sha512(input);
            assert_hash_equality!(digest, expected);
            Ok(())
        } else if let Some(expected) = self.sha256 {
            let digest = openssl::sha::sha256(input);
            assert_hash_equality!(digest, expected);
            Ok(())
        } else {
            bail!("No trusted checksum found - verification not possible.");
        }
    }

    /// Merge two instances of `CheckSums`.
    pub fn merge(&mut self, rhs: &CheckSums) -> Result<(), Error> {
        match (self.sha512, rhs.sha512) {
            (_, None) => {}
            (None, Some(sha512)) => self.sha512 = Some(sha512),
            (Some(left), Some(right)) => assert_hash_equality!(left, right),
        };
        match (self.sha256, rhs.sha256) {
            (_, None) => {}
            (None, Some(sha256)) => self.sha256 = Some(sha256),
            (Some(left), Some(right)) => assert_hash_equality!(left, right),
        };
        match (self.sha1, rhs.sha1) {
            (_, None) => {}
            (None, Some(sha1)) => self.sha1 = Some(sha1),
            (Some(left), Some(right)) => assert_hash_equality!(left, right),
        };
        match (self.md5, rhs.md5) {
            (_, None) => {}
            (None, Some(md5)) => self.md5 = Some(md5),
            (Some(left), Some(right)) => assert_hash_equality!(left, right),
        };

        Ok(())
    }
}

/// Deserialize every paragraph of an index file like Packages or Sources.
///
/// Deserializing the whole file as one sequence would end it without an error at the first
/// paragraph that lacks a mandatory field, dropping that paragraph and all following ones.
fn deserialize_paragraphs<T: DeserializeOwned>(input: &[u8]) -> Result<Vec<T>, Error> {
    let mut entries = Vec::new();
    // byte offset and line number of the current paragraph's first line
    let mut paragraph = None;
    let mut offset = 0;
    for (index, line) in input.split_inclusive(|&byte| byte == b'\n').enumerate() {
        match (line == b"\n", paragraph) {
            (false, None) => paragraph = Some((offset, index + 1)),
            (true, Some((start, line_number))) => {
                entries.push(deserialize_paragraph(&input[start..offset], line_number)?);
                paragraph = None;
            }
            _ => {}
        }
        offset += line.len();
    }
    if let Some((start, line_number)) = paragraph {
        entries.push(deserialize_paragraph(&input[start..], line_number)?);
    }
    Ok(entries)
}

fn deserialize_paragraph<T: DeserializeOwned>(paragraph: &[u8], line: usize) -> Result<T, Error> {
    T::deserialize(Deserializer::new(paragraph))
        .map_err(|err| format_err!("invalid paragraph starting at line {line} - {err}"))
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Entry {
        package: String,
        version: String,
    }

    #[test]
    fn test_paragraphs_separated_by_any_number_of_empty_lines() {
        let input =
            b"\nPackage: a\nVersion: 1\n\n\nPackage: b\nVersion: 2\n\nPackage: c\nVersion: 3";
        let entries: Vec<Entry> = super::deserialize_paragraphs(input).unwrap();
        let entries: Vec<(&str, &str)> = entries
            .iter()
            .map(|entry| (entry.package.as_str(), entry.version.as_str()))
            .collect();
        assert_eq!(entries, [("a", "1"), ("b", "2"), ("c", "3")]);
    }

    #[test]
    fn test_paragraph_without_mandatory_field_fails() {
        let input = b"Package: a\nVersion: 1\n\nPackage: b\n\nPackage: c\nVersion: 3\n";
        let err = super::deserialize_paragraphs::<Entry>(input).unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid paragraph starting at line 4 - missing field `Version`"
        );
    }
}
