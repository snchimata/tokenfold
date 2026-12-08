//! Index selected fields in already validated provider JSON without copying wire text.

const CHUNK_BYTES: usize = 4096;

pub(super) fn object<'a, const N: usize>(
    input: &'a str,
    fields: [&str; N],
    expired: &dyn Fn() -> bool,
) -> Option<[Option<&'a str>; N]> {
    let mut scan = Scan::new(input, expired);
    let mut selected = [None; N];
    scan.expect(b'{')?;
    scan.space()?;
    if scan.peek() != Some(b'}') {
        loop {
            scan.space()?;
            let (quoted, escapes) = scan.string()?;
            let decoded;
            let name = if escapes {
                decoded = tokenfold_core::transforms::json::read_json_checked::<String>(
                    quoted.as_bytes(),
                    expired,
                )
                .ok()??;
                &decoded
            } else {
                &quoted[1..quoted.len() - 1]
            };
            scan.expect(b':')?;
            let value = scan.value()?;
            if let Some(i) = fields.iter().position(|field| *field == name)
                && selected[i].replace(value).is_some()
            {
                return None;
            }
            scan.space()?;
            if scan.peek() != Some(b',') {
                break;
            }
            scan.next()?;
        }
    }
    scan.expect(b'}')?;
    scan.finish()?;
    // Track explicit nulls for duplicate detection before mapping them to absent fields.
    Some(selected.map(|span| span.filter(|value| *value != "null")))
}

pub(super) fn array<'a, T>(
    input: &'a str,
    expired: &dyn Fn() -> bool,
    mut select: impl FnMut(&'a str) -> Option<T>,
) -> Option<Vec<T>> {
    let mut scan = Scan::new(input, expired);
    let mut items = Vec::new();
    scan.expect(b'[')?;
    scan.space()?;
    if scan.peek() != Some(b']') {
        loop {
            items.push(select(scan.value()?)?);
            scan.space()?;
            if scan.peek() != Some(b',') {
                break;
            }
            scan.next()?;
        }
    }
    scan.expect(b']')?;
    scan.finish()?;
    Some(items)
}

struct Scan<'a, 'clock> {
    input: &'a str,
    pos: usize,
    next_poll: usize,
    expired: &'clock dyn Fn() -> bool,
}

impl<'a, 'clock> Scan<'a, 'clock> {
    fn new(input: &'a str, expired: &'clock dyn Fn() -> bool) -> Self {
        Self {
            input,
            expired,
            pos: 0,
            next_poll: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        if self.pos >= self.next_poll {
            if (self.expired)() {
                return None;
            }
            self.next_poll = self.pos.saturating_add(CHUNK_BYTES);
        }
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn space(&mut self) -> Option<()> {
        while self.peek().is_some_and(space) {
            self.next()?;
        }
        Some(())
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        self.space()?;
        (self.next()? == byte).then_some(())
    }

    fn finish(&mut self) -> Option<()> {
        self.space()?;
        (self.peek().is_none() && !(self.expired)()).then_some(())
    }

    fn string(&mut self) -> Option<(&'a str, bool)> {
        let start = self.pos;
        if self.next()? != b'"' {
            return None;
        }
        let mut escapes = false;
        loop {
            match self.next()? {
                b'"' => return Some((self.input.get(start..self.pos)?, escapes)),
                b'\\' => {
                    escapes = true;
                    self.next()?;
                }
                _ => {}
            }
        }
    }

    fn value(&mut self) -> Option<&'a str> {
        self.space()?;
        let start = self.pos;
        match self.peek()? {
            b'"' => return self.string().map(|(span, _)| span),
            b'{' | b'[' => {
                // serde_json already validated the grammar and its recursion limit of 128.
                // This walk only matches exact wire boundaries, not decoded values.
                let mut ends = [0; 128];
                let mut depth = 0;
                loop {
                    match self.peek()? {
                        b'"' => {
                            self.string()?;
                        }
                        b'{' | b'[' => {
                            *ends.get_mut(depth)? = if self.next()? == b'{' { b'}' } else { b']' };
                            depth += 1;
                        }
                        b'}' | b']' => {
                            if self.next()? != ends[depth - 1] {
                                return None;
                            }
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {
                            self.next()?;
                        }
                    }
                }
            }
            _ => {
                while self
                    .peek()
                    .is_some_and(|byte| !space(byte) && !matches!(byte, b',' | b']' | b'}'))
                {
                    self.next()?;
                }
            }
        }
        (start != self.pos)
            .then(|| self.input.get(start..self.pos))
            .flatten()
    }
}

fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_exact_unicode_and_escaped_spans_without_reserializing() {
        let input = r#"{ "note":"\u03a9", "m\u0065ssages":[ { "content":"雪\/\u0061" }, null, ["ignored"] ] }"#;
        let [messages, note] = object(input, ["messages", "note"], &|| false).unwrap();
        assert_eq!(note, Some(r#""\u03a9""#));
        let items = array(messages.unwrap(), &|| false, Some).unwrap();
        let [text] = object(items[0], ["content"], &|| false).unwrap();
        let text = text.unwrap();
        assert_eq!(text, r#""雪\/\u0061""#);
        assert_eq!(text.as_ptr(), input[input.find(text).unwrap()..].as_ptr());
        assert_eq!(&items[1..], &[r#"null"#, r#"["ignored"]"#]);
    }

    #[test]
    fn rejects_ambiguous_fields_mismatched_brackets_and_trailing_data() {
        for bad in [
            r#"{"role":null,"r\u006fle":"tool"}"#,
            r#"{"role":[1}}"#,
            r#"{"role":"tool"} {}"#,
        ] {
            assert!(object(bad, ["role"], &|| false).is_none(), "{bad}");
        }
        assert!(array("[1,]", &|| false, Some).is_none());
        assert_eq!(
            object(r#"{"role":null,"extra":1,"extra":2}"#, ["role"], &|| false),
            Some([None])
        );
    }
}
