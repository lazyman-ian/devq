//! Unix accepts non-UTF-8 arguments. Preserve their bytes across the string-based
//! classifier and worker flag rewriting. NUL cannot appear in actual argv.
use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
};

pub fn decode(arg: OsString) -> String {
    let bytes = match arg.into_string() {
        Ok(s) => return s,
        Err(raw) => raw.into_vec(),
    };
    use std::fmt::Write;
    let mut s = String::new();
    for part in bytes.utf8_chunks() {
        s.push_str(part.valid());
        for byte in part.invalid() {
            write!(s, "\0{byte:02x}").unwrap();
        }
    }
    s
}

pub fn encode(s: &str) -> Cow<'_, OsStr> {
    if !s.contains('\0') {
        return Cow::Borrowed(OsStr::new(s));
    }
    let mut parts = s.split('\0');
    let mut bytes = parts.next().unwrap().as_bytes().to_vec();
    for part in parts {
        let Some(b) = part.get(..2).and_then(|s| u8::from_str_radix(s, 16).ok()) else {
            // An invalid internal marker must fail at exec, never lose bytes.
            return Cow::Borrowed(OsStr::from_bytes(s.as_bytes()));
        };
        bytes.push(b);
        bytes.extend_from_slice(&part.as_bytes()[2..]);
    }
    Cow::Owned(OsString::from_vec(bytes))
}

#[test]
fn round_trip() {
    for bytes in [&b"\\u0000ff\\\xff\xfeX"[..], b"\xf0\x80a\x01", b""] {
        let arg = decode(OsString::from_vec(bytes.to_vec()));
        assert_eq!(encode(&arg).as_bytes(), bytes);
    }
}
