use http::HeaderValue;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

// char::is_control() misses bidi controls that can disguise the extension, as well as common
// invisible characters such as zero-width spaces.
fn is_unsafe_format(c: char) -> bool {
    matches!(
        c,
        '\u{ad}' | '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}'
    )
}

/// How the client should present a response (RFC 6266).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentDisposition {
    Attachment,
    Inline,
}

impl ContentDisposition {
    /// Build a `Content-Disposition` header value with a UTF-8 filename and a quoted ASCII
    /// fallback for clients that do not support `filename*`.
    ///
    /// Trim whitespace and common invisible formatting characters. Replace control characters,
    /// bidirectional controls, other common invisible formatting characters, line breaks and path
    /// separators with underscores. Within the name, preserve zero-width joiners and non-joiners
    /// and the Mongolian vowel separator. Empty names, `.` and `..` become `download`.
    ///
    /// Callers must choose an appropriate extension, media type and disposition. This is not a
    /// filesystem path validator.
    ///
    /// ```
    /// use http::{Response, header};
    /// use proxmox_http::ContentDisposition;
    ///
    /// let disposition = ContentDisposition::Attachment.with_filename("Bestätigung.pdf");
    /// let response = Response::builder()
    ///     .header(header::CONTENT_DISPOSITION, disposition)
    ///     .body(())?;
    /// # Ok::<(), http::Error>(())
    /// ```
    pub fn with_filename(self, name: &str) -> HeaderValue {
        let kind = match self {
            Self::Attachment => "attachment",
            Self::Inline => "inline",
        };
        let name = match name.trim_matches(|c: char| {
            c.is_whitespace()
                || is_unsafe_format(c)
                || matches!(c, '\u{180e}' | '\u{200c}' | '\u{200d}')
        }) {
            "" | "." | ".." => "download",
            name => name,
        };
        let name = name.replace(
            |c: char| {
                c.is_control()
                    || is_unsafe_format(c)
                    || matches!(c, '/' | '\\' | '\u{2028}' | '\u{2029}')
            },
            "_",
        );
        let fallback = name.replace(
            |c: char| !c.is_ascii_alphanumeric() && !matches!(c, ' ' | '-' | '_' | '.'),
            "_",
        );
        let encoded = utf8_percent_encode(&name, NON_ALPHANUMERIC);
        HeaderValue::try_from(format!(
            "{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}"
        ))
        .expect("filename parameters contain only printable ASCII")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use percent_encoding::percent_decode_str;

    #[test]
    fn unicode_download() {
        let value = ContentDisposition::Attachment.with_filename("Bestätigung.pdf");
        assert_eq!(
            value,
            "attachment; filename=\"Best_tigung.pdf\"; filename*=UTF-8''Best%C3%A4tigung%2Epdf"
        );
    }

    #[test]
    fn filename_parameters() {
        for (input, fallback, expected) in [
            (" a b-1.txt ", "a b-1.txt", "a b-1.txt"),
            ("日本語.pdf", "___.pdf", "日本語.pdf"),
            ("a\";b'%20", "a__b__20", "a\";b'%20"),
            ("a\r\nb\0\u{7f}", "a__b__", "a__b__"),
            ("a\u{2028}b\u{2029}c", "a_b_c", "a_b_c"),
            ("../a\\b.pdf", ".._a_b.pdf", ".._a_b.pdf"),
            ("a\u{202e}fdp.exe", "a_fdp.exe", "a_fdp.exe"),
            ("a\u{2066}b\u{2069}.txt", "a_b_.txt", "a_b_.txt"),
            ("a\u{61c}\u{200f}b", "a__b", "a__b"),
            ("a\u{200b}\u{feff}b", "a__b", "a__b"),
            ("\u{200b}", "download", "download"),
            ("\u{200c}\u{200d}", "download", "download"),
            (
                "\u{180e}a\u{180e}b.txt\u{180e}",
                "a_b.txt",
                "a\u{180e}b.txt",
            ),
            ("a\u{2060}b.txt", "a_b.txt", "a_b.txt"),
            ("گزارش\u{200c}ها.pdf", "________.pdf", "گزارش\u{200c}ها.pdf"),
            ("👩\u{200d}💻.txt", "___.txt", "👩\u{200d}💻.txt"),
            ("\u{feff} ..\u{2060}", "download", "download"),
            ("", "download", "download"),
            (" . ", "download", "download"),
            ("..", "download", "download"),
        ] {
            let value = ContentDisposition::Inline.with_filename(input);
            let (prefix, encoded) = value
                .to_str()
                .unwrap()
                .split_once("; filename*=UTF-8''")
                .unwrap();
            assert_eq!(prefix, format!("inline; filename=\"{fallback}\""));
            assert!(
                encoded
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'%')
            );
            assert_eq!(percent_decode_str(encoded).decode_utf8().unwrap(), expected);
        }
    }
}
