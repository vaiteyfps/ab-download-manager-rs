//! Just enough HTTP for the app's API on this PC.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const TIMEOUT: Duration = Duration::from_secs(10);
/// The app's answers are much shorter.
const MAX_ANSWER: u64 = 64 * 1024;

/// An answer as it came, with its head.
pub(crate) struct Answer(String);

impl Answer {
    /// The status code.
    pub(crate) fn status(&self) -> Option<u16> {
        self.0.split(' ').nth(1)?.parse().ok()
    }

    /// The value of a header.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let head = self.0.split("\r\n\r\n").next()?;
        let mut headers = head.lines().filter_map(|line| line.split_once(':'));
        headers.find(|(known, _)| known.trim().eq_ignore_ascii_case(name)).map(|(_, value)| value.trim())
    }

    /// What comes after the head.
    pub(crate) fn body(&self) -> &str {
        self.0.split_once("\r\n\r\n").map_or("", |(_, body)| body.trim())
    }
}

/// Send a POST request with one more header to a port of this PC.
pub(crate) fn post(port: u16, path: &str, (name, value): (&str, &str), body: &str) -> io::Result<Answer> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), CONNECT_TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let request = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         {name}: {value}\r\n\
         \r\n\
         {body}",
        body.len()
    );
    stream.write_all(request.as_bytes())?;
    let mut answer = Vec::new();
    stream.take(MAX_ANSWER).read_to_end(&mut answer)?;
    Ok(Answer(String::from_utf8_lossy(&answer).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        let answer = Answer("HTTP/1.1 400 Bad Request\r\ncontent-length: 14\r\nX-Proof : abc \r\n\r\ninvalid: item\n".into());
        assert_eq!(answer.status(), Some(400));
        assert_eq!((answer.header("x-proof"), answer.header("invalid")), (Some("abc"), None));
        assert_eq!(answer.body(), "invalid: item");
    }

    #[test]
    fn answers_of_other_programs() {
        for text in ["", "SSH-2.0-OpenSSH_9.5\r\n", "HTTP/1.1 nonsense"] {
            let answer = Answer(text.into());
            assert_eq!((answer.status(), answer.header("x-proof"), answer.body()), (None, None, ""), "{text}");
        }
    }
}
