//! URI Related helpers, such as `build_authority`

use std::net::Ipv6Addr;

use anyhow::Error;
use anyhow::bail;
use anyhow::format_err;
use http::uri::{Authority, InvalidUri};
use serde_json::Value;

// Build an [`Authority`](http::uri::Authority) from a combination of `host` and `port`, ensuring that
// IPv6 addresses are enclosed in brackets.
pub fn build_authority(host: &str, port: u16) -> Result<Authority, InvalidUri> {
    // Ipv6Addr does not parse a zone ID. Preserve it verbatim, including an escaped '%' separator.
    let address = host
        .split_once('%')
        .filter(|(_, zone)| {
            !zone.is_empty()
                && zone
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b))
        })
        .map_or(host, |(addr, _)| addr);
    if address.parse::<Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}").parse()
    } else {
        format!("{host}:{port}").parse()
    }
}

pub fn json_object_to_query(data: Value) -> Result<String, Error> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());

    let object = data.as_object().ok_or_else(|| {
        format_err!("json_object_to_query: got wrong data type (expected object).")
    })?;

    for (key, value) in object {
        match value {
            Value::Bool(b) => {
                query.append_pair(key, &b.to_string());
            }
            Value::Number(n) => {
                query.append_pair(key, &n.to_string());
            }
            Value::String(s) => {
                query.append_pair(key, s);
            }
            Value::Array(arr) => {
                for element in arr {
                    match element {
                        Value::Bool(b) => {
                            query.append_pair(key, &b.to_string());
                        }
                        Value::Number(n) => {
                            query.append_pair(key, &n.to_string());
                        }
                        Value::String(s) => {
                            query.append_pair(key, s);
                        }
                        _ => bail!(
                            "json_object_to_query: unable to handle complex array data types."
                        ),
                    }
                }
            }
            _ => bail!("json_object_to_query: unable to handle complex data types."),
        }
    }

    Ok(query.finish())
}

#[cfg(test)]
mod tests {
    use super::build_authority;

    #[test]
    fn build_authority_brackets_ipv6_literals() {
        assert_eq!(build_authority("::1", 443).unwrap().as_str(), "[::1]:443");
        assert_eq!(build_authority("::", 8006).unwrap().as_str(), "[::]:8006");
        assert_eq!(
            build_authority("2001:db8::1", 8006).unwrap().as_str(),
            "[2001:db8::1]:8006"
        );
        for host in ["fe80::1%eth0", "fe80::1:2:3:4%25eth0"] {
            assert_eq!(
                build_authority(host, 443).unwrap().as_str(),
                format!("[{host}]:443")
            );
        }
        assert_eq!(build_authority("[::1]", 443).unwrap().as_str(), "[::1]:443");
        assert_eq!(
            build_authority("127.0.0.1", 443).unwrap().as_str(),
            "127.0.0.1:443"
        );
        assert_eq!(
            build_authority("example.com", 443).unwrap().as_str(),
            "example.com:443"
        );
        assert!(build_authority("example.com:80", 443).is_err());
    }
}
