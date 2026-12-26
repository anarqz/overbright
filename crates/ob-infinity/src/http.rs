//! HTTPS with JSON bodies, as the Infinity SDK does it: HTTPS only (but for a service on this computer, which is how the
//! tests and a developer run one), no cookies, no redirects.
pub use infinity::http::{Http, Method, QUICK, Reply, is_local};

/// `text` as one path segment of an address.
pub fn segment(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_segment_is_escaped() {
        assert_eq!(segment("a b/c"), "a%20b%2Fc");
    }
}
