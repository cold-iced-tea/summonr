use serde_json::Value;
use std::io::{Read, Write};
pub const MAX_FRAME: usize = 64 * 1024 * 1024;
/// Maximum upfront allocation before payload bytes actually arrive.
const INITIAL_FRAME_CAPACITY: usize = 64 * 1024;

pub fn write_frame(s: &mut impl Write, v: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(v)?;
    if body.len() > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    s.write_all(&(body.len() as u32).to_be_bytes())?;
    s.write_all(&body)?;
    s.flush()
}

pub fn read_frame(s: &mut impl Read) -> std::io::Result<Option<Value>> {
    let mut len = [0u8; 4];
    loop {
        match s.read(&mut len[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    s.read_exact(&mut len[1..])?;
    let n = u32::from_be_bytes(len) as usize;
    if n > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut body = Vec::with_capacity(n.min(INITIAL_FRAME_CAPACITY));
    s.by_ref().take(n as u64).read_to_end(&mut body)?;
    if body.len() != n {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "truncated frame body",
        ));
    }
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    #[test]
    fn oversized_frame_is_rejected_before_writing_header() {
        let mut stream = Vec::new();
        let value = Value::String("a".repeat(MAX_FRAME));
        assert!(write_frame(&mut stream, &value).is_err());
        assert!(stream.is_empty());
    }

    #[test]
    fn partial_header_is_not_clean_eof() {
        let mut reader = &[0, 0][..];
        assert_eq!(
            read_frame(&mut reader).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn whet_kills_interrupted_read_frame_mutant() {
        // Kills foil-summonr-d264c570 (L21: e.kind() == Interrupted -> !=)
        struct InterruptOnce {
            interrupted: bool,
            payload: Vec<u8>,
            pos: usize,
        }
        impl Read for InterruptOnce {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(std::io::Error::new(ErrorKind::Interrupted, "eintr"));
                }
                let n = buf.len().min(self.payload.len() - self.pos);
                buf[..n].copy_from_slice(&self.payload[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }
        let mut framed = Vec::new();
        write_frame(&mut framed, &serde_json::json!({"ok": true})).unwrap();
        let mut reader = InterruptOnce {
            interrupted: false,
            payload: framed,
            pos: 0,
        };
        assert_eq!(
            read_frame(&mut reader).unwrap(),
            Some(serde_json::json!({"ok": true}))
        );
    }

    #[test]
    fn whet_r31_exact_max_frame_boundary_for_write_and_read() {
        // Kills foil-summonr-df537fb6 (L7: body.len() > MAX_FRAME -> >=)
        // JSON string adds 2 bytes for quotes, so MAX_FRAME - 2 chars serializes to exact MAX_FRAME bytes.
        let exact_val = Value::String("a".repeat(MAX_FRAME - 2));
        write_frame(&mut std::io::sink(), &exact_val).expect("exact MAX_FRAME body must succeed");

        // Kills foil-summonr-3b088f45 (L27: n > MAX_FRAME -> >=)
        // Header declaring exact MAX_FRAME must pass the size guard and hit UnexpectedEof on empty body,
        // rather than failing with "frame too large".
        let exact_header = (MAX_FRAME as u32).to_be_bytes();
        let err = read_frame(&mut exact_header.as_slice()).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn r25_0004_large_header_eof_does_not_preallocate_max_frame() {
        struct MaxBufTracker {
            header: [u8; 4],
            pos: usize,
            max_read_buf: usize,
        }
        impl Read for MaxBufTracker {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.pos < 4 {
                    let take = buf.len().min(4 - self.pos);
                    buf[..take].copy_from_slice(&self.header[self.pos..self.pos + take]);
                    self.pos += take;
                    return Ok(take);
                }
                self.max_read_buf = self.max_read_buf.max(buf.len());
                Ok(0)
            }
        }
        let mut reader = MaxBufTracker {
            header: (MAX_FRAME as u32).to_be_bytes(),
            pos: 0,
            max_read_buf: 0,
        };
        let err = read_frame(&mut reader).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
        assert!(
            reader.max_read_buf <= INITIAL_FRAME_CAPACITY,
            "read_frame pre-allocated {} bytes (> {} cap) before payload arrived",
            reader.max_read_buf,
            INITIAL_FRAME_CAPACITY
        );
    }

    #[test]
    fn r25_0004_chunked_frame_above_initial_capacity_round_trips() {
        let big = Value::String("x".repeat(INITIAL_FRAME_CAPACITY + 16 * 1024));
        let mut framed = Vec::new();
        write_frame(&mut framed, &big).unwrap();
        let mut cursor = framed.as_slice();
        let got = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(got, big);
    }
}

#[test]
fn ipc_wire_vector_and_read_limits() {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &serde_json::json!({"v":1})).unwrap();
    assert_eq!(bytes, b"\0\0\0\x07{\"v\":1}");
    assert!(read_frame(&mut &[][..]).unwrap().is_none());
    let oversized = (MAX_FRAME as u32 + 1).to_be_bytes();
    assert!(read_frame(&mut oversized.as_slice())
        .unwrap_err()
        .to_string()
        .contains("too large"));
    for input in [b"\0\0\0\x02{".as_slice(), b"\0\0\0\x01\xff", b"\0\0\0\x00"] {
        assert!(read_frame(&mut &input[..]).is_err());
    }
}
