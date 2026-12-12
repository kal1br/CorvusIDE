//! Content-Length framing used by the Language Server Protocol.

use std::io::{self, BufRead};

/// Wrap a JSON payload into an LSP frame: `Content-Length: N\r\n\r\n<bytes>`.
pub fn encode_message(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 32);
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(body);
    out
}

/// Read one framed message. Returns `Ok(None)` on a clean EOF.
pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            // EOF before any header line.
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            content_length = rest.trim().parse::<usize>().ok();
        }
        // Other headers (e.g. Content-Type) are ignored on purpose.
    }

    let len = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrip_simple_payload() {
        let body = br#"{"jsonrpc":"2.0","method":"initialized"}"#;
        let framed = encode_message(body);
        let expected_header = format!("Content-Length: {}\r\n\r\n", body.len());
        assert!(framed.starts_with(expected_header.as_bytes()));

        let mut cursor = Cursor::new(framed);
        let decoded = read_message(&mut cursor).unwrap().unwrap();
        assert_eq!(decoded, body);
    }

    #[test]
    fn roundtrip_two_messages() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&encode_message(b"{\"id\":1}"));
        stream.extend_from_slice(&encode_message(b"{\"id\":2}"));

        let mut cursor = Cursor::new(stream);
        assert_eq!(read_message(&mut cursor).unwrap().unwrap(), b"{\"id\":1}");
        assert_eq!(read_message(&mut cursor).unwrap().unwrap(), b"{\"id\":2}");
        assert!(read_message(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn handles_content_type_header() {
        let body = b"{}";
        let raw = b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 2\r\n\r\n{}";
        let mut cursor = Cursor::new(raw.to_vec());
        assert_eq!(read_message(&mut cursor).unwrap().unwrap(), body);
    }

    #[test]
    fn missing_content_length_is_an_error() {
        let raw = b"X-Foo: bar\r\n\r\n{}";
        let mut cursor = Cursor::new(raw.to_vec());
        assert!(read_message(&mut cursor).is_err());
    }
}
