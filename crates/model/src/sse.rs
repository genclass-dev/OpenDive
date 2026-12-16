// Incremental server-sent-events parser.
//
// Role: turn the raw bytes of a streaming HTTP body into events, one complete line at a time.
// Invariants:
// - Works on bytes, never on `str`: a line ends at LF, CR or CRLF, and none of those bytes can
//   occur inside a multi-byte UTF-8 sequence, so text split across network chunks is safe.
// - A `data:` line is offered to the sink the moment the line is complete (`boundary == false`).
//   The sink says whether it could use it. If it could not (a payload spread over several
//   `data:` lines), the lines are joined with LF and offered again on every further line and
//   one last time at the blank line or the end of the stream (`boundary == true`).
// - Comment lines (":..."), unknown fields, a leading byte-order mark and a last line without
//   a line ending are all tolerated.
// - Nothing is buffered beyond the current unfinished line and an unconsumed payload.

/// One event, or the part of it seen so far.
#[derive(Debug)]
pub struct SseEvent<'a> {
    /// Value of the last `event:` line of this event; empty when there was none.
    pub event: &'a str,
    /// The data: one line, or several lines joined with LF.
    pub data: &'a [u8],
    /// True when the event is over (blank line or end of stream): the last offer of this data.
    pub boundary: bool,
}

/// Parser state. Feed it chunks as they arrive, then call `finish` once.
#[derive(Default)]
pub struct SseParser {
    line: Vec<u8>,
    skip_lf: bool,
    started: bool,
    event: String,
    data: Vec<u8>,
    has_data: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Consume one chunk. `sink` is called for every data offer and returns whether it used it.
    pub fn feed<F>(&mut self, mut chunk: &[u8], sink: &mut F)
    where
        F: FnMut(SseEvent<'_>) -> bool,
    {
        if self.skip_lf && !chunk.is_empty() {
            if chunk[0] == b'\n' {
                chunk = &chunk[1..];
            }
            self.skip_lf = false;
        }
        while !chunk.is_empty() {
            let Some(i) = chunk.iter().position(|&b| b == b'\n' || b == b'\r') else {
                self.line.extend_from_slice(chunk);
                return;
            };
            let terminator = chunk[i];
            if self.line.is_empty() {
                self.process_line(&chunk[..i], sink);
            } else {
                self.line.extend_from_slice(&chunk[..i]);
                let mut line = std::mem::take(&mut self.line);
                self.process_line(&line, sink);
                line.clear();
                self.line = line;
            }
            chunk = &chunk[i + 1..];
            if terminator == b'\r' {
                match chunk.first() {
                    Some(b'\n') => chunk = &chunk[1..],
                    Some(_) => {}
                    None => self.skip_lf = true,
                }
            }
        }
    }

    /// The stream ended: flush a last line that had no line ending and close the open event.
    pub fn finish<F>(&mut self, sink: &mut F)
    where
        F: FnMut(SseEvent<'_>) -> bool,
    {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.process_line(&line, sink);
        }
        self.dispatch(sink);
    }

    fn process_line<F>(&mut self, mut line: &[u8], sink: &mut F)
    where
        F: FnMut(SseEvent<'_>) -> bool,
    {
        if !self.started {
            self.started = true;
            if line.starts_with(&[0xEF, 0xBB, 0xBF]) {
                line = &line[3..];
            }
        }
        if line.is_empty() {
            self.dispatch(sink);
            return;
        }
        if line[0] == b':' {
            return;
        }
        let (field, value) = match line.iter().position(|&b| b == b':') {
            Some(i) => {
                let v = &line[i + 1..];
                (&line[..i], v.strip_prefix(b" ").unwrap_or(v))
            }
            None => (line, &[][..]),
        };
        match field {
            b"data" => {
                if !self.has_data {
                    // The usual case: one line is one payload. Offer it without copying.
                    if sink(SseEvent {
                        event: &self.event,
                        data: value,
                        boundary: false,
                    }) {
                        return;
                    }
                    self.data.extend_from_slice(value);
                    self.has_data = true;
                } else {
                    self.data.push(b'\n');
                    self.data.extend_from_slice(value);
                    if sink(SseEvent {
                        event: &self.event,
                        data: &self.data,
                        boundary: false,
                    }) {
                        self.data.clear();
                        self.has_data = false;
                    }
                }
            }
            b"event" => {
                self.event.clear();
                self.event.push_str(&String::from_utf8_lossy(value));
            }
            _ => {}
        }
    }

    fn dispatch<F>(&mut self, sink: &mut F)
    where
        F: FnMut(SseEvent<'_>) -> bool,
    {
        if self.has_data {
            sink(SseEvent {
                event: &self.event,
                data: &self.data,
                boundary: true,
            });
            self.data.clear();
            self.has_data = false;
        }
        self.event.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `input` in pieces of `step` bytes; collect (event, data, boundary) of every offer
    /// the sink accepts. The sink accepts data that is complete JSON, "[DONE]", or final.
    fn run(input: &[u8], step: usize) -> Vec<(String, String, bool)> {
        let mut out = Vec::new();
        let mut p = SseParser::new();
        let mut sink = |ev: SseEvent<'_>| {
            let ok = ev.data == b"[DONE]"
                || serde_json::from_slice::<serde_json::Value>(ev.data).is_ok()
                || ev.boundary;
            if ok {
                out.push((
                    ev.event.to_string(),
                    String::from_utf8_lossy(ev.data).into_owned(),
                    ev.boundary,
                ));
            }
            ok
        };
        for c in input.chunks(step.max(1)) {
            p.feed(c, &mut sink);
        }
        p.finish(&mut sink);
        out
    }

    #[test]
    fn single_line_events_are_offered_before_the_blank_line() {
        let mut p = SseParser::new();
        let mut seen = Vec::new();
        let mut sink = |ev: SseEvent<'_>| {
            seen.push((String::from_utf8_lossy(ev.data).into_owned(), ev.boundary));
            true
        };
        p.feed(b"data: {\"a\":1}\n", &mut sink);
        assert_eq!(seen, vec![("{\"a\":1}".to_string(), false)]);
    }

    #[test]
    fn every_split_position_gives_the_same_events() {
        let input = "\u{feff}: keep-alive comment\r\nevent: delta\r\ndata: {\"t\":\"h\u{e9}llo \u{1F600}\"}\r\n\r\nid: 7\nretry: 100\ndata: {\"t\":\n  data:{\"t\":2}\n\ndata: {\rdata: \"multi\": true\rdata: }\r\rdata: [DONE]";
        // Note: "  data:" above is an unknown field name (leading spaces) and is ignored, so the
        // first `{"t":` stays incomplete and is only offered at its blank line.
        let whole = run(input.as_bytes(), input.len());
        assert_eq!(
            whole,
            vec![
                (
                    "delta".to_string(),
                    "{\"t\":\"h\u{e9}llo \u{1F600}\"}".to_string(),
                    false
                ),
                ("".to_string(), "{\"t\":".to_string(), true),
                ("".to_string(), "{\n\"multi\": true\n}".to_string(), false),
                ("".to_string(), "[DONE]".to_string(), false),
            ]
        );
        for step in 1..input.len() {
            assert_eq!(run(input.as_bytes(), step), whole, "step {step}");
        }
    }

    #[test]
    fn consecutive_data_lines_without_blank_lines_are_separate_payloads() {
        let got = run(b"data: {\"n\":1}\ndata: {\"n\":2}\ndata: {\"n\":3}", 5);
        assert_eq!(got.len(), 3);
        assert!(got.iter().all(|g| !g.2));
    }

    #[test]
    fn data_without_space_and_empty_stream() {
        assert_eq!(run(b"data:{\"n\":1}\n\n", 3)[0].1, "{\"n\":1}");
        assert!(run(b"", 1).is_empty());
        assert!(run(b"\n\n: only comments\n\n", 2).is_empty());
    }
}
