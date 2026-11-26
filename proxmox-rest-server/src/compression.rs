use anyhow::{Error, bail};
use hyper::header;

/// Possible Compression Methods, order determines preference (later is preferred)
#[derive(Eq, Ord, PartialEq, PartialOrd, Debug)]
pub enum CompressionMethod {
    Deflate,
    //    Gzip,
    //    Brotli,
}

impl CompressionMethod {
    pub fn content_encoding(&self) -> header::HeaderValue {
        header::HeaderValue::from_static(self.extension())
    }

    pub fn extension(&self) -> &'static str {
        match *self {
            //            CompressionMethod::Brotli => "br",
            //            CompressionMethod::Gzip => "gzip",
            CompressionMethod::Deflate => "deflate",
        }
    }
}

impl std::str::FromStr for CompressionMethod {
    type Err = Error;

    /// Parse one entry of an `Accept-Encoding` list, i.e. a coding with optional parameters.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let Some((coding, q)) = parse_coding_qvalue(s) else {
            bail!("compression format not accepted");
        };

        //            "br" => Ok(CompressionMethod::Brotli),
        //            "gzip" => Ok(CompressionMethod::Gzip),
        if !coding.eq_ignore_ascii_case("deflate") {
            bail!("unknown compression format");
        }

        // a weight of zero states that the client does not accept this coding at all
        if q == 0 {
            bail!("compression format not accepted");
        }

        Ok(CompressionMethod::Deflate)
    }
}

/// Content codings supported for precompressed static file sidecars.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum StaticEncoding {
    Brotli,
    Gzip,
}

impl StaticEncoding {
    pub(crate) fn content_encoding(self) -> header::HeaderValue {
        header::HeaderValue::from_static(match self {
            Self::Brotli => "br",
            Self::Gzip => "gzip",
        })
    }

    pub(crate) fn sidecar_extension(self) -> &'static str {
        match self {
            Self::Brotli => "br",
            Self::Gzip => "gz",
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum StaticRepresentation {
    Precompressed(StaticEncoding),
    LiveDeflate,
    Identity,
}

/// Parsed `Accept-Encoding` preferences for static asset negotiation (RFC 9110 section 12.5.3).
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct StaticAcceptEncoding {
    br: Option<u16>,
    gzip: Option<u16>,
    deflate: Option<u16>,
    identity: Option<u16>,
    wildcard: Option<u16>,
}

impl StaticAcceptEncoding {
    pub(crate) fn from_headers(headers: &http::HeaderMap) -> Self {
        let mut parsed = Self::default();
        for value in headers.get_all(header::ACCEPT_ENCODING) {
            let Ok(encodings) = value.to_str() else {
                continue;
            };
            for item in encodings.split(',') {
                let Some((coding, q)) = parse_coding_qvalue(item) else {
                    continue;
                };
                let slot = if coding.eq_ignore_ascii_case("br") {
                    &mut parsed.br
                } else if coding.eq_ignore_ascii_case("gzip")
                    || coding.eq_ignore_ascii_case("x-gzip")
                {
                    &mut parsed.gzip
                } else if coding.eq_ignore_ascii_case("deflate") {
                    &mut parsed.deflate
                } else if coding.eq_ignore_ascii_case("identity") {
                    &mut parsed.identity
                } else if coding == "*" {
                    &mut parsed.wildcard
                } else {
                    continue;
                };

                *slot = Some(match *slot {
                    Some(0) => 0,
                    _ if q == 0 => 0,
                    Some(prev) => prev.max(q),
                    None => q,
                });
            }
        }
        parsed
    }

    /// Order acceptable representations by client weight descending, breaking ties by server
    /// preference (Brotli sidecar > Gzip sidecar > Identity > live Deflate). Unmentioned
    /// `identity` remains acceptable as a fallback below positively requested codings unless
    /// excluded by `*;q=0`.
    pub(crate) fn ranked_candidates(
        &self,
        allow_sidecars: bool,
        allow_live_compression: bool,
    ) -> Vec<StaticRepresentation> {
        let mut ranked: Vec<((u16, u8), StaticRepresentation)> = Vec::with_capacity(4);

        if allow_sidecars {
            if let Some(q) = self.br.or(self.wildcard).filter(|&q| q > 0) {
                ranked.push((
                    (q, 4),
                    StaticRepresentation::Precompressed(StaticEncoding::Brotli),
                ));
            }
            if let Some(q) = self.gzip.or(self.wildcard).filter(|&q| q > 0) {
                ranked.push((
                    (q, 3),
                    StaticRepresentation::Precompressed(StaticEncoding::Gzip),
                ));
            }
        }

        if allow_live_compression && let Some(q) = self.deflate.or(self.wildcard).filter(|&q| q > 0)
        {
            ranked.push(((q, 1), StaticRepresentation::LiveDeflate));
        }

        match self.identity.or(self.wildcard) {
            Some(0) => {}
            Some(q) => ranked.push(((q, 2), StaticRepresentation::Identity)),
            None => ranked.push(((0, 2), StaticRepresentation::Identity)),
        }

        ranked.sort_by(|(a, _), (b, _)| b.cmp(a));
        ranked.into_iter().map(|(_, rep)| rep).collect()
    }
}

/// Parse one comma-separated entry of an `Accept-Encoding` header into `(coding, q_thousandths)`.
///
/// Returns `None` if the coding is empty or any `q` parameter falls outside the RFC 9110 grammar.
pub(crate) fn parse_coding_qvalue(item: &str) -> Option<(&str, u16)> {
    let (coding, parameters) = match item.split_once(';') {
        Some((coding, parameters)) => (coding.trim(), Some(parameters)),
        None => (item.trim(), None),
    };

    if coding.is_empty() {
        return None;
    }

    let mut q = 1000u16;
    for parameter in parameters.into_iter().flat_map(|p| p.split(';')) {
        let Some((name, value)) = parameter.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("q") {
            let parsed = parse_qvalue(value.trim())?;
            q = q.min(parsed);
        }
    }

    Some((coding, q))
}

/// Parse an RFC 9110 section 12.4.2 qvalue into thousandths (`0..=1000`).
///
/// The grammar allows `0` and `1` with at most three fractional digits, and nothing else.
fn parse_qvalue(value: &str) -> Option<u16> {
    let (integer, fraction) = match value.split_once('.') {
        Some((integer, fraction)) => (integer, fraction),
        None => (value, ""),
    };

    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    match integer {
        "1" => fraction.bytes().all(|b| b == b'0').then_some(1000),
        "0" => {
            let mut q = 0u16;
            let mut scale = 100u16;
            for b in fraction.bytes() {
                q += u16::from(b - b'0') * scale;
                scale /= 10;
            }
            Some(q)
        }
        _ => None,
    }
}

pub(crate) fn extract_compression_method(headers: &http::HeaderMap) -> Option<CompressionMethod> {
    let mut accepted = false;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(encodings) = value.to_str() else {
            continue;
        };
        for encoding in encodings.split(',') {
            let Some((coding, q)) = parse_coding_qvalue(encoding) else {
                continue;
            };
            if coding.eq_ignore_ascii_case("deflate") {
                if q == 0 {
                    return None;
                }
                accepted = true;
            }
        }
    }
    accepted.then_some(CompressionMethod::Deflate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(name: &'static str, value: &str) -> http::HeaderMap {
        let mut map = http::HeaderMap::new();
        map.insert(
            header::HeaderName::from_static(name),
            value.parse().unwrap(),
        );
        map
    }

    #[test]
    fn a_weight_of_zero_means_not_acceptable() {
        for encoding in ["deflate;q=0", "deflate;q=0.0", "deflate;q=0.000"] {
            assert!(
                encoding.parse::<CompressionMethod>().is_err(),
                "accepted {encoding}"
            );
        }
    }

    #[test]
    fn a_positive_weight_is_accepted() {
        for encoding in ["deflate", "deflate;q=1", "deflate;q=0.5", "deflate;q=0.001"] {
            assert_eq!(
                encoding.parse::<CompressionMethod>().unwrap(),
                CompressionMethod::Deflate,
                "rejected {encoding}"
            );
        }
    }

    #[test]
    fn optional_whitespace_around_the_parameters_is_allowed() {
        for encoding in ["deflate ;q=0", "deflate; q=0", " deflate ; q = 0 "] {
            assert!(
                encoding.parse::<CompressionMethod>().is_err(),
                "accepted {encoding}"
            );
        }
        for encoding in ["deflate ;q=1", "DEFLATE", "deflate ; q = 0.5"] {
            assert_eq!(
                encoding.parse::<CompressionMethod>().unwrap(),
                CompressionMethod::Deflate,
                "rejected {encoding}"
            );
        }
    }

    #[test]
    fn a_weight_outside_the_grammar_is_not_an_acceptance() {
        for encoding in [
            "deflate;q=2",
            "deflate;q=1.5",
            "deflate;q=1e-3",
            "deflate;q=0.0001",
        ] {
            assert!(
                encoding.parse::<CompressionMethod>().is_err(),
                "accepted {encoding}"
            );
        }
    }

    #[test]
    fn other_encodings_are_not_accepted() {
        for encoding in ["gzip", "br", "deflate;q=", "identity"] {
            assert!(
                encoding.parse::<CompressionMethod>().is_err(),
                "accepted {encoding}"
            );
        }
    }

    #[test]
    fn compression_is_only_picked_up_from_accept_encoding() {
        let deflate = headers("accept-encoding", "deflate");
        assert_eq!(
            extract_compression_method(&deflate),
            Some(CompressionMethod::Deflate)
        );

        let weighted = headers("accept-encoding", "br, gzip;q=0.8, deflate;q=0.5");
        assert_eq!(
            extract_compression_method(&weighted),
            Some(CompressionMethod::Deflate)
        );

        assert_eq!(
            extract_compression_method(&headers("accept-encoding", "gzip")),
            None
        );
        assert_eq!(extract_compression_method(&http::HeaderMap::new()), None);
    }

    #[test]
    fn compression_weights_are_not_split_from_their_coding() {
        for value in ["deflate ;q=0", "deflate; q=0", "gzip, deflate ; q = 0"] {
            assert_eq!(
                extract_compression_method(&headers("accept-encoding", value)),
                None,
                "accepted {value}"
            );
        }
    }

    #[test]
    fn deflate_compression_reads_all_accept_encoding_headers() {
        let mut map = headers("accept-encoding", "br, gzip");
        map.append(header::ACCEPT_ENCODING, "deflate;q=0.5".parse().unwrap());
        assert_eq!(
            extract_compression_method(&map),
            Some(CompressionMethod::Deflate)
        );

        map.append(header::ACCEPT_ENCODING, "deflate;q=0".parse().unwrap());
        assert_eq!(extract_compression_method(&map), None);

        let mut refused_first = headers("accept-encoding", "deflate;q=0");
        refused_first.append(header::ACCEPT_ENCODING, "deflate;q=1".parse().unwrap());
        assert_eq!(extract_compression_method(&refused_first), None);
    }

    #[test]
    fn static_negotiation_ranks_representations_by_weight_and_tiebreak() {
        use StaticEncoding::{Brotli, Gzip};
        use StaticRepresentation::{Identity, LiveDeflate, Precompressed};

        let rank = |value: &str, sidecars: bool, live: bool| {
            StaticAcceptEncoding::from_headers(&headers("accept-encoding", value))
                .ranked_candidates(sidecars, live)
        };

        assert_eq!(
            rank("gzip, deflate, br", true, true),
            vec![
                Precompressed(Brotli),
                Precompressed(Gzip),
                LiveDeflate,
                Identity
            ]
        );
        assert_eq!(
            rank("gzip;q=0.1, deflate;q=1", true, true),
            vec![LiveDeflate, Precompressed(Gzip), Identity]
        );
        assert_eq!(
            rank("identity;q=1, gzip;q=0.5", true, true),
            vec![Identity, Precompressed(Gzip)]
        );
        assert_eq!(
            rank("*, identity;q=0", true, true),
            vec![Precompressed(Brotli), Precompressed(Gzip), LiveDeflate]
        );
        assert_eq!(
            rank("br;q=0, *", true, true),
            vec![Precompressed(Gzip), Identity, LiveDeflate]
        );
        assert_eq!(rank("identity;q=0", true, true), vec![]);
        assert_eq!(
            rank("x-gzip;q=0.8", true, false),
            vec![Precompressed(Gzip), Identity]
        );
    }
}
