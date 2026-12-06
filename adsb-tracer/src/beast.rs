//! Incremental parser for the Beast binary format (dump1090 port 30005).
//!
//! Each frame is `0x1a`, a type byte, a 6-byte timestamp, a 1-byte signal
//! level and the payload. Any `0x1a` after the type byte is doubled.
//!
//! | type  | payload            |
//! |-------|--------------------|
//! | `'1'` | 2-byte Mode A/C    |
//! | `'2'` | 7-byte Mode S      |
//! | `'3'` | 14-byte Mode S     |
//! | `'4'` | 14-byte status     |

const ESC: u8 = 0x1a;
const META_LEN: usize = 7; // timestamp + signal level

fn payload_len(kind: u8) -> Option<usize> {
    match kind {
        b'1' => Some(2),
        b'2' => Some(7),
        b'3' | b'4' => Some(14),
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
pub struct Frame {
    pub kind: u8,
    pub payload: Vec<u8>,
}

#[derive(Default)]
pub struct BeastParser {
    buf: Vec<u8>,
}

enum Step {
    Frame(Frame, usize),
    Resync(usize),
    NeedMore,
}

impl BeastParser {
    pub fn feed(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Returns the next complete frame, or `None` if more data is needed.
    /// Malformed input is skipped until the next frame start.
    pub fn next_frame(&mut self) -> Option<Frame> {
        loop {
            match self.step() {
                Step::Frame(frame, used) => {
                    self.buf.drain(..used);
                    return Some(frame);
                }
                Step::Resync(skip) => {
                    self.buf.drain(..skip);
                }
                Step::NeedMore => return None,
            }
        }
    }

    fn step(&self) -> Step {
        let buf = &self.buf;
        let Some(start) = buf.iter().position(|&b| b == ESC) else {
            return if buf.is_empty() { Step::NeedMore } else { Step::Resync(buf.len()) };
        };
        if start > 0 {
            return Step::Resync(start);
        }
        let Some(&kind) = buf.get(1) else {
            return Step::NeedMore;
        };
        let Some(len) = payload_len(kind) else {
            return Step::Resync(1);
        };
        let want = META_LEN + len;
        let mut out = Vec::with_capacity(want);
        let mut i = 2;
        while out.len() < want {
            match (buf.get(i), buf.get(i + 1)) {
                (None, _) | (Some(&ESC), None) => return Step::NeedMore,
                (Some(&ESC), Some(&ESC)) => {
                    out.push(ESC);
                    i += 2;
                }
                // A lone escape is the start of the next frame: this one was cut short.
                (Some(&ESC), Some(_)) => return Step::Resync(i),
                (Some(&b), _) => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        let payload = out.split_off(META_LEN);
        Step::Frame(Frame { kind, payload }, i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frames_with_escapes_and_noise() {
        let mut p = BeastParser::default();
        let long: Vec<u8> = (0..14).map(|i| if i == 3 { ESC } else { i }).collect();
        let mut stream = vec![0x00, 0x42]; // noise before sync
        stream.extend([ESC, b'3', 1, 2, 3, 4, 5, 6, 7]);
        long.iter().for_each(|&b| {
            stream.push(b);
            if b == ESC {
                stream.push(ESC);
            }
        });
        stream.extend([ESC, b'2', 0, 0, 0, 0, 0, 0, 9, 1, 2, 3, 4, 5, 6, 7]);

        // Feed one byte at a time to exercise partial frames.
        let frames: Vec<Frame> = stream
            .iter()
            .flat_map(|b| {
                p.feed(std::slice::from_ref(b));
                std::iter::from_fn(|| p.next_frame()).collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(
            frames,
            vec![
                Frame { kind: b'3', payload: long },
                Frame { kind: b'2', payload: vec![1, 2, 3, 4, 5, 6, 7] },
            ]
        );
    }

    #[test]
    fn resyncs_after_truncated_frame() {
        let mut p = BeastParser::default();
        p.feed(&[ESC, b'3', 1, 2, 3]); // cut short
        p.feed(&[ESC, b'1', 0, 0, 0, 0, 0, 0, 0, 0xaa, 0xbb]);
        assert_eq!(p.next_frame(), Some(Frame { kind: b'1', payload: vec![0xaa, 0xbb] }));
        assert_eq!(p.next_frame(), None);
    }
}
