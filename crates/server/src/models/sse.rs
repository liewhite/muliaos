//! Server-Sent Events：字节流拆成一条条事件的 `data`。

#[derive(Default)]
pub struct Decoder {
    /// 还没收完的一行
    line: Vec<u8>,
    data: Vec<String>,
}

impl Decoder {
    /// 收进一段字节，返回这时收完的事件。
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut events = Vec::new();
        for piece in bytes.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(piece);
            if piece.ends_with(b"\n") {
                let line = std::mem::take(&mut self.line);
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end_matches(['\n', '\r']);
                if let Some(data) = line.strip_prefix("data:") {
                    self.data.push(data.strip_prefix(' ').unwrap_or(data).to_string());
                } else if line.is_empty() && !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data).join("\n"));
                }
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_events_however_the_bytes_arrive() {
        let text = ": ping\r\n\r\nevent: a\r\ndata: 第一\r\ndata:二\r\n\r\ndata: x\n\ndata: unfinished\n";
        for size in [1, 2, 7, text.len()] {
            let mut decoder = Decoder::default();
            let events: Vec<_> = text.as_bytes().chunks(size).flat_map(|c| decoder.feed(c)).collect();
            assert_eq!(events, ["第一\n二", "x"]);
        }
    }
}
