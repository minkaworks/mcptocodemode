//! A server-sent events parser.

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Event {
    pub event: String,
    pub data: String,
    pub id: Option<String>,
}

#[derive(Default)]
pub struct Parser {
    buffer: Vec<u8>,
    /// Bytes at the front of `buffer` already searched for a line end.
    scanned: usize,
    #[cfg(test)]
    visited: usize,
    event: String,
    data: Vec<String>,
    id: Option<String>,
}

impl Parser {
    /// Feed bytes and get the events they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Event> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut start = 0;
        while let Some(end) = self.next_line_end() {
            let line = &self.buffer[start..end];
            start = end + 1;
            let line = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line));
            if line.is_empty() {
                if !self.data.is_empty() || !self.event.is_empty() {
                    events.push(Event {
                        event: if self.event.is_empty() { "message".into() } else { std::mem::take(&mut self.event) },
                        data: self.data.join("\n"),
                        id: self.id.clone(),
                    });
                }
                self.data.clear();
                self.event.clear();
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = match line.find(':') {
                Some(colon) => {
                    let value = &line[colon + 1..];
                    (&line[..colon], value.strip_prefix(' ').unwrap_or(value))
                }
                None => (&*line, ""),
            };
            match field {
                "event" => self.event = value.to_string(),
                "data" => self.data.push(value.to_string()),
                "id" => self.id = Some(value.to_string()),
                _ => {}
            }
        }
        // Once per push: taking lines out one by one would move the rest of the buffer each time.
        self.buffer.drain(..start);
        self.scanned -= start;
        events
    }

    /// The next `\n` in the buffer. Each byte is searched once, however many chunks a line takes.
    fn next_line_end(&mut self) -> Option<usize> {
        let rest = &self.buffer[self.scanned..];
        let found = rest.iter().position(|b| *b == b'\n');
        let searched = found.map_or(rest.len(), |at| at + 1);
        #[cfg(test)]
        {
            self.visited += searched;
        }
        self.scanned += searched;
        found.map(|_| self.scanned - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events_across_chunks() {
        let mut parser = Parser::default();
        assert!(parser.push(b"event: endpoint\r\ndata: /mess").is_empty());
        let events = parser.push(b"ages?id=1\r\n\r\ndata: {\"a\":1}\n: comment\n\n");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event, "endpoint");
        assert_eq!(events[0].data, "/messages?id=1");
        assert_eq!(events[1].event, "message");
        assert_eq!(events[1].data, "{\"a\":1}");
    }

    /// The parser before it remembered what it had searched: the oracle for the current one.
    #[derive(Default)]
    struct Rescanning {
        buffer: Vec<u8>,
        event: String,
        data: Vec<String>,
        id: Option<String>,
    }

    impl Rescanning {
        fn push(&mut self, bytes: &[u8]) -> Vec<Event> {
            self.buffer.extend_from_slice(bytes);
            let mut events = Vec::new();
            while let Some(at) = self.buffer.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.buffer.drain(..=at).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                let line = String::from_utf8_lossy(&line).into_owned();
                if line.is_empty() {
                    if !self.data.is_empty() || !self.event.is_empty() {
                        events.push(Event {
                            event: if self.event.is_empty() { "message".into() } else { std::mem::take(&mut self.event) },
                            data: self.data.join("\n"),
                            id: self.id.clone(),
                        });
                    }
                    self.data.clear();
                    self.event.clear();
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                let (field, value) = match line.find(':') {
                    Some(colon) => {
                        let value = &line[colon + 1..];
                        (&line[..colon], value.strip_prefix(' ').unwrap_or(value))
                    }
                    None => (line.as_str(), ""),
                };
                match field {
                    "event" => self.event = value.to_string(),
                    "data" => self.data.push(value.to_string()),
                    "id" => self.id = Some(value.to_string()),
                    _ => {}
                }
            }
            events
        }
    }

    /// Both parsers get the same chunks and must agree after every one.
    fn assert_same<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<Event> {
        let (mut parser, mut oracle) = (Parser::default(), Rescanning::default());
        let mut all = Vec::new();
        for chunk in chunks {
            let events = parser.push(chunk);
            assert_eq!(events, oracle.push(chunk), "chunk {chunk:?}");
            assert_eq!(parser.buffer, oracle.buffer);
            assert_eq!(parser.scanned, parser.buffer.len());
            all.extend(events);
        }
        all
    }

    #[test]
    fn a_chunk_can_end_anywhere() {
        let stream = "id: 7\r\nevent: message\r\ndata: ñandú 🦀\r\ndata:second\n\r\n: ping\n\ndata: tail\n\n".as_bytes();
        let whole = assert_same([stream]);
        assert_eq!(whole.len(), 2);
        assert_eq!(whole[0].data, "ñandú 🦀\nsecond");
        assert_eq!(assert_same(stream.chunks(1)), whole);
        for cut in 0..=stream.len() {
            assert_eq!(assert_same([&stream[..cut], &stream[cut..]]), whole, "cut at {cut}");
        }
    }

    #[test]
    fn matches_the_rescanning_parser_on_random_streams_and_chunks() {
        const PIECES: [&[u8]; 16] = [
            b"\n",
            b"\n",
            b"\r\n",
            b"\r\n",
            b"\r",
            b":",
            b" ",
            b"data: ",
            b"data:",
            b"event: message",
            b"id: 1",
            b"retry: 5",
            b"{\"a\":1}",
            "ñ🦀".as_bytes(),
            b"\xff\xf0\x9f",
            b"x",
        ];
        // xorshift with a fixed seed, so a failure repeats.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut events = 0;
        for _ in 0..3000 {
            let stream: Vec<u8> = (0..below(80)).flat_map(|_| PIECES[below(PIECES.len())].to_vec()).collect();
            let largest = 1 + below(40);
            let mut chunks = Vec::new();
            let mut rest = stream.as_slice();
            while !rest.is_empty() {
                // Zero-length chunks included.
                let (chunk, after) = rest.split_at(below(largest + 1).min(rest.len()));
                chunks.push(chunk);
                rest = after;
            }
            events += assert_same(chunks).len();
        }
        assert!(events > 1000, "only {events} events");
    }

    #[test]
    fn searches_each_byte_once_when_a_line_spans_many_chunks() {
        let mut stream = b"data: ".to_vec();
        stream.resize(1_000_000, b'x');
        stream.extend_from_slice(b"\n\n");
        let mut parser = Parser::default();
        let events: Vec<Event> = stream.chunks(1000).flat_map(|chunk| parser.push(chunk)).collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data.len(), 1_000_000 - 6);
        assert_eq!(parser.visited, stream.len());
    }
}
