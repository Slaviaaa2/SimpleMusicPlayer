use url::Url;

/// Desktop launchers, drag and drop and MPRIS all hand over local files as
/// `file://` URIs, while the rest of the player works with plain paths.
/// Anything else (paths, `http(s)` URLs) is returned unchanged.
pub fn source_from_uri(source: &str) -> String {
    Url::parse(source)
        .ok()
        .filter(|url| url.scheme() == "file")
        .and_then(|url| url.to_file_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| source.to_string())
}

/// Parses a `text/uri-list` payload (RFC 2483: CRLF-separated, `#` comments).
pub fn parse_uri_list(payload: &str) -> Vec<String> {
    payload
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(source_from_uri)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_paths_and_web_urls_alone() {
        for source in ["/music/a b.mp3", "D:\\Music\\a.mp3", "https://example.com/?v=%20"] {
            assert_eq!(source_from_uri(source), source);
        }
    }

    #[test]
    #[cfg(unix)]
    fn decodes_file_uris() {
        assert_eq!(
            source_from_uri("file:///music/%E6%9B%B2%20%231.mp3"),
            "/music/曲 #1.mp3"
        );
    }

    #[test]
    #[cfg(unix)]
    fn parses_uri_list_with_comments_and_crlf() {
        assert_eq!(
            parse_uri_list("# comment\r\nfile:///music/a%20b.mp3\r\nhttps://example.com/x\r\n\r\n"),
            ["/music/a b.mp3", "https://example.com/x"]
        );
    }
}
