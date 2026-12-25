//! Server-sent event framing, read a chunk at a time and bounded.

/// Longest line, and most data in one event, that are read.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Frames {
    line: Vec<u8>,
    /// The last line ended in CR, so a LF right after it belongs to it.
    skip_lf: bool,
    name: Vec<u8>,
    data: Vec<u8>,
    has_data: bool,
}

impl Frames {
    /// Gives `event` the name and data of each event that `bytes` complete,
    /// until it returns `false`. `false` if a limit was passed.
    pub(crate) fn read(
        &mut self,
        bytes: &[u8],
        mut event: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> bool {
        let mut rest = bytes;
        while !rest.is_empty() {
            if std::mem::take(&mut self.skip_lf) && rest[0] == b'\n' {
                rest = &rest[1..];
                continue;
            }
            let end = rest.iter().position(|&b| b == b'\n' || b == b'\r');
            let part = &rest[..end.unwrap_or(rest.len())];
            if self.line.len() + part.len() > MAX_LINE_BYTES {
                return false;
            }
            self.line.extend_from_slice(part);
            let Some(end) = end else { break };
            self.skip_lf = rest[end] == b'\r';
            rest = &rest[end + 1..];

            let line = std::mem::take(&mut self.line);
            if line.is_empty() {
                let more = !std::mem::take(&mut self.has_data) || event(&self.name, &self.data);
                self.name.clear();
                self.data.clear();
                if !more {
                    break;
                }
                continue;
            }
            let colon = line.iter().position(|&b| b == b':');
            let (field, value) = match colon {
                Some(at) => (&line[..at], &line[at + 1..]),
                None => (&line[..], &[][..]),
            };
            let value = value.strip_prefix(b" ").unwrap_or(value);
            match field {
                b"event" => self.name = value.to_vec(),
                b"data" => {
                    if self.data.len() + value.len() >= MAX_EVENT_BYTES {
                        return false;
                    }
                    if self.has_data {
                        self.data.push(b'\n');
                    }
                    self.has_data = true;
                    self.data.extend_from_slice(value);
                }
                // A comment, or a field that changes nothing here.
                _ => {}
            }
        }
        true
    }
}
