use super::{
    pattern::{self, Token},
    render::Moment,
    *,
};

type Segments = Vec<(Parts, &'static str)>;
fn separator(f: &Format) -> String {
    f.settings
        .locale
        .lookup("interval")
        .unwrap_or("{0}\u{2009}–\u{2009}{1}")
        .replace("{0}", "")
        .replace("{1}", "")
}

fn shared(text: String) -> (Parts, &'static str) {
    let mut part = Parts::default();
    part.put("literal", text);
    (part, "shared")
}
impl Format {
    /// CLDR interval patterns combine fields repeated for each endpoint
    /// with common prefix/suffix fields. Keep the same boundaries for
    /// formatting a single string and formatting styled parts.
    fn interval(&self, a: &Moment, b: &Moment, key: &str, diff: char) -> Option<Segments> {
        let read = |key: &str| {
            self.settings
                .locale
                .lookup(&format!("interval/{key}/{diff}"))
        };
        let pat = read(key).or_else(|| read(&key.replace("MMMM", "MMM")))?;
        let mut tokens = pattern::parse(pat);
        self.adjust(&mut tokens);
        let mut positions = [(usize::MAX, 0usize); 11];
        for (i, token) in tokens.iter().enumerate() {
            if let Token::Field(c, _) = token {
                let p = &mut positions[pattern::field(*c)];
                p.0 = p.0.min(i);
                p.1 = i;
            }
        }
        let mut left = usize::MAX;
        let mut mid = 0;
        let mut right = usize::MAX;
        let mut end = 0;
        for &(x, y) in &positions {
            if x < y {
                left = left.min(x);
                mid = mid.max(x);
                right = right.min(y);
                end = end.max(y)
            }
        }
        if left == usize::MAX || mid >= right {
            return None;
        }
        let mut out = Vec::new();
        for (start, stop, date, source) in [
            (0, left, a, "shared"),
            (left, mid + 1, a, "startRange"),
            (mid + 1, right, a, "shared"),
            (right, end + 1, b, "endRange"),
            (end + 1, tokens.len(), b, "shared"),
        ] {
            if start < stop {
                out.push((self.render(&tokens[start..stop], date), source))
            }
        }
        Some(out)
    }
    fn range_parts(&self, a: &Moment, b: &Moment) -> Segments {
        let pat = &self.pattern;
        let first = self.render(&pat.tokens, a);
        let second = self.render(&pat.tokens, b);
        if first.0 == second.0 {
            return vec![(first, "shared")];
        }
        let same_date = a.fields[..3] == b.fields[..3];
        if pat.time.is_empty() {
            let diff = if a.cal.year != b.cal.year {
                'y'
            } else if a.cal.month != b.cal.month {
                'M'
            } else {
                'd'
            };
            if let Some(parts) = self.interval(a, b, &pat.date_key, diff) {
                return parts;
            }
        } else if same_date || pat.date.is_empty() {
            let diff = if self.twelve() && a.fields[3] / 12 != b.fields[3] / 12 {
                'a'
            } else if a.fields[3] != b.fields[3] {
                if self.twelve() { 'h' } else { 'H' }
            } else if a.fields[4] != b.fields[4] {
                'm'
            } else {
                's'
            };
            let mut out = self.interval(a, b, &pat.time_key, diff).unwrap_or_else(|| {
                vec![
                    (self.render(&pat.time, a), "startRange"),
                    shared(separator(self)),
                    (self.render(&pat.time, b), "endRange"),
                ]
            });
            if !pat.date.is_empty() {
                let lead_date = pat.glue.starts_with("{1}");
                let glue = pat
                    .glue
                    .replace("{1}", "")
                    .replace("{0}", "")
                    .replace('\'', "");
                let date = (self.render(&pat.date, a), "shared");
                if lead_date {
                    out.insert(0, shared(glue));
                    out.insert(0, date)
                } else {
                    out.push(shared(glue));
                    out.push(date)
                }
            }
            return out;
        }
        vec![
            (first, "startRange"),
            shared(separator(self)),
            (second, "endRange"),
        ]
    }
}
pub(super) fn format(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], parts: bool) -> Value {
    let s = instance(rt, &t)?;
    let Service::Date(f) = &s.service else {
        return Err(incompatible(rt));
    };
    let [x, y, ..] = args else {
        return Err(rt.throw_str("TypeError: missing endpoint"));
    };
    if matches!(x, JsVal::Undefined) || matches!(y, JsVal::Undefined) {
        return Err(rt.throw_str("TypeError: missing endpoint"));
    }
    // ToDateTimeFormattable runs for each argument in order, even
    // when comparing the resulting kinds will throw a TypeError.
    let mut endpoint = |v: &JsVal| -> Result<(Option<FormatInput>, f64), JsVal> {
        if let Some(value) = format_input(rt, v) {
            Ok((Some(value), value.ms))
        } else {
            Ok((None, date::clip(rt.number_checked(v)?)))
        }
    };
    let (first, start) = endpoint(x)?;
    let (second, end) = endpoint(y)?;
    let adjusted;
    let (f, start, end) = match (first, second) {
        (None, None) => {
            if !start.is_finite() || !end.is_finite() {
                return Err(rt.throw_str("RangeError: invalid date"));
            }
            (f, start, end)
        }
        (Some(a), Some(b)) if a.kind == b.kind => {
            adjusted = f.clone().for_temporal(rt, a, false)?;
            f.clone().for_temporal(rt, b, false)?;
            (&adjusted, a.ms, b.ms)
        }
        _ => return Err(rt.throw_str("TypeError: incompatible date range endpoints")),
    };
    let a = f.moment(rt, start)?;
    let b = f.moment(rt, end)?;
    let items = f.range_parts(&a, &b);
    if parts {
        let mut out = Vec::new();
        for (part, source) in items {
            out.extend(part.values(rt, None, Some(source)))
        }
        Ok(JsVal::Object(rt.alloc_array(out)))
    } else {
        Ok(JsVal::str(
            items.iter().map(|(p, _)| p.text()).collect::<String>(),
        ))
    }
}
