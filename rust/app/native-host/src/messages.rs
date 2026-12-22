//! The messages between the browser and this program: JSON, each after its length in four
//! bytes.

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{self, ErrorKind, Read, Write};

/// Far more than the extension ever sends.
const MAX_REQUEST: usize = 4 * 1024 * 1024;
/// Chrome takes no longer replies.
const MAX_REPLY: usize = 1024 * 1024;

/// A request or its reply.
#[derive(Serialize, Deserialize)]
pub(crate) struct Message {
    /// Chosen by the extension; a reply has the id of its request.
    pub(crate) id: String,
    pub(crate) content: Content,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Content {
    /// What to do. Replies have none.
    pub(crate) action: Option<String>,
    #[serde(default)]
    is_error: bool,
    /// JSON as a text: what the action needs, or what came of it.
    #[serde(default)]
    pub(crate) payload: String,
}

impl Message {
    fn reply(id: &str, result: Result<(), String>) -> Self {
        let (is_error, payload) = match result {
            Ok(()) => (false, "true".to_owned()),
            Err(message) => (true, json!({ "errorType": null, "message": message }).to_string()),
        };
        Self { id: id.to_owned(), content: Content { action: None, is_error, payload } }
    }
}

/// The JSON of the next message; `None` when the browser has closed the connection.
pub(crate) fn read(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0; 4];
    match input.read_exact(&mut length) {
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    let length = u32::from_ne_bytes(length) as usize;
    if length == 0 || length > MAX_REQUEST {
        return Err(io::Error::new(ErrorKind::InvalidData, format!("invalid message size {length}")));
    }
    let mut json = vec![0; length];
    input.read_exact(&mut json)?;
    Ok(Some(json))
}

/// Tell the extension what came of its request `id`.
pub(crate) fn write_reply(output: &mut impl Write, id: &str, result: Result<(), String>) -> io::Result<()> {
    let mut json = serde_json::to_vec(&Message::reply(id, result))?;
    if json.len() > MAX_REPLY {
        json = serde_json::to_vec(&Message::reply(id, Err("reply too large".into())))?;
    }
    output.write_all(&(json.len() as u32).to_ne_bytes())?;
    output.write_all(&json)?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(length: usize, json: &[u8]) -> Vec<u8> {
        [&(length as u32).to_ne_bytes(), json].concat()
    }

    #[test]
    fn requests_are_read_one_by_one() {
        let input = [frame(2, b"{}"), frame(4, b"null")].concat();
        let mut input = input.as_slice();
        assert_eq!(read(&mut input).unwrap().as_deref(), Some(b"{}".as_slice()));
        assert_eq!(read(&mut input).unwrap().as_deref(), Some(b"null".as_slice()));
        assert_eq!(read(&mut input).unwrap(), None);
    }

    #[test]
    fn requests_have_a_size_limit() {
        for length in [0, MAX_REQUEST + 1, u32::MAX as usize] {
            let error = read(&mut frame(length, b"").as_slice()).unwrap_err();
            assert_eq!(error.to_string(), format!("invalid message size {length}"));
        }
        assert_eq!(read(&mut frame(MAX_REQUEST, &vec![b' '; MAX_REQUEST]).as_slice()).unwrap().unwrap().len(), MAX_REQUEST);
        assert!(read(&mut frame(3, b"{}").as_slice()).is_err(), "cut off");
    }

    fn reply(result: Result<(), String>) -> String {
        let mut output = Vec::new();
        write_reply(&mut output, "B_1", result).unwrap();
        let json = read(&mut output.as_slice()).unwrap().unwrap();
        String::from_utf8(json).unwrap()
    }

    #[test]
    fn replies_have_the_form_that_the_extension_expects() {
        assert_eq!(reply(Ok(())), r#"{"id":"B_1","content":{"action":null,"isError":false,"payload":"true"}}"#);
        assert_eq!(
            reply(Err("no \"luck\"".into())),
            r#"{"id":"B_1","content":{"action":null,"isError":true,"payload":"{\"errorType\":null,\"message\":\"no \\\"luck\\\"\"}"}}"#
        );
    }

    #[test]
    fn replies_have_a_size_limit() {
        let long = reply(Err("x".repeat(MAX_REPLY)));
        assert!(long.contains("reply too large") && long.len() < 200, "{long}");
    }
}
