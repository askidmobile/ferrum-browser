//! CLDR component skeletons and LDML date field patterns. Quoted text
//! never becomes a field, including when two quotes denote an apostrophe.
use super::Format;
#[derive(Clone, Debug)]
pub(super) enum Token {
    Text(String),
    Field(char, usize),
}
#[derive(Default, Clone)]
pub(super) struct Pattern {
    pub tokens: Vec<Token>,
    pub date: Vec<Token>,
    pub time: Vec<Token>,
    pub date_key: String,
    pub time_key: String,
    pub glue: String,
}
pub(super) fn parse(pattern: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut literal = String::new();
    let mut quote = false;
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.next_if_eq(&'\'').is_some() {
                literal.push('\'')
            } else {
                quote = !quote
            }
        } else if !quote && c.is_ascii_alphabetic() {
            if !literal.is_empty() {
                tokens.push(Token::Text(std::mem::take(&mut literal)))
            }
            let mut width = 1;
            while chars.next_if_eq(&c).is_some() {
                width += 1
            }
            tokens.push(Token::Field(c, width))
        } else {
            literal.push(if c == '\u{202f}' { ' ' } else { c })
        }
    }
    if !literal.is_empty() {
        tokens.push(Token::Text(literal))
    }
    tokens
}
pub(super) fn field(c: char) -> usize {
    match c {
        'E' | 'c' | 'e' => 0,
        'G' => 1,
        'y' | 'r' | 'u' | 'Y' | 'U' => 2,
        'L' | 'M' => 3,
        'd' => 4,
        'a' | 'B' | 'b' => 5,
        'H' | 'h' | 'K' | 'k' => 6,
        'm' => 7,
        's' => 8,
        'S' => 9,
        _ => 10,
    }
}
pub(super) fn style(c: char, w: usize) -> &'static str {
    match field(c) {
        0 | 1 | 5 => match w {
            4 => "long",
            5 => "narrow",
            _ => "short",
        },
        3 if w >= 3 => match w {
            4 => "long",
            5 => "narrow",
            _ => "short",
        },
        9 => ["", "1", "2", "3"][w.min(3)],
        10 => {
            if w >= 4 {
                "long"
            } else {
                "short"
            }
        }
        _ => {
            if w == 2 {
                "2-digit"
            } else {
                "numeric"
            }
        }
    }
}
fn width(s: &str) -> usize {
    match s {
        "2-digit" => 2,
        "short" => 3,
        "long" => 4,
        "narrow" => 5,
        _ => 1,
    }
}
impl Format {
    fn date_pattern(&self, key: &str) -> Option<&'static str> {
        let lookup =
            |calendar: &str, key: &str| self.settings.locale.lookup(&format!("{calendar}/{key}"));
        match self.calendar {
            "gregory" => lookup("gregory", key),
            "iso8601" => lookup("iso8601", key).or_else(|| lookup("gregory", key)),
            "chinese" | "dangi" => lookup(self.calendar, key)
                .or_else(|| lookup("chinese", key))
                .or_else(|| lookup("chinese", &key.replacen("pattern/y", "pattern/yyyy", 1)))
                .or_else(|| lookup("gregory", key)),
            _ => lookup(self.calendar, key)
                .or_else(|| lookup("generic", key))
                .or_else(|| lookup("gregory", key)),
        }
    }
    fn select_date(&self) -> (String, String) {
        if let Some(style) = self.date_style {
            let pat = self
                .date_pattern(&format!("date/{style}/"))
                .unwrap_or("y-MM-dd");
            let key = match style {
                "short" => "yMd",
                "medium" => "yMMMd",
                "full" => "yMMMMEd",
                _ => "yMMMMd",
            };
            return (key.into(), pat.into());
        }
        let [weekday, era, year, month, day, ..] = self.fields;
        let mut key = String::new();
        if era.is_some()
            || year.is_some()
                && !matches!(
                    self.calendar,
                    "gregory" | "iso8601" | "chinese" | "dangi" | "hebrew"
                )
        {
            key.push('G')
        }
        if year.is_some() {
            key.push('y')
        }
        if let Some(m) = month {
            key.push_str(match m {
                "narrow" | "long" => "MMMM",
                "short" => "MMM",
                _ => "M",
            })
        }
        if weekday.is_some() {
            key.push('E')
        }
        if day.is_some() {
            key.push('d')
        }
        if key.is_empty() {
            return (key, String::new());
        }
        if self.calendar == "iso8601" && key == "yMd" {
            return (key, "y-MM-dd".into());
        }
        if self.calendar == "hebrew" && year.is_some() && month.is_some() && day.is_some() {
            return (key, "d MMMM y".into());
        }
        let find = |k: &str| self.date_pattern(&format!("pattern/{k}"));
        let mut fallback = key.clone();
        let mut pat = find(&key);
        if pat.is_none() && key.contains("MMMM") {
            fallback = key.replace("MMMM", "MMM");
            pat = find(&fallback)
        }
        let value = if let Some(pattern) = pat {
            pattern.to_owned()
        } else if weekday.is_some()
            && let Some(pattern) = find(&fallback.replace('E', ""))
        {
            format!("E, {pattern}")
        } else if era.is_some()
            && let Some(pattern) = find(&fallback.replace('G', ""))
        {
            format!("{pattern} G")
        } else {
            ["E", "y", "M", "d", "G"]
                .into_iter()
                .filter(|s| key.contains(s))
                .collect::<Vec<_>>()
                .join(" ")
        };
        (key, value)
    }
    fn select_time(&self) -> (String, String) {
        let lookup = |k: &str| self.settings.locale.lookup(&format!("gregory/pattern/{k}"));
        let [_, _, _, _, _, period, hour, minute, second, fraction, zone] = self.fields;
        let mut key = String::new();
        let mut style_zone = None;
        let mut has_hour = hour.is_some();
        let mut has_minute = minute.is_some();
        let mut has_second = second.is_some();
        if let Some(style) = self.time_style {
            has_hour = true;
            has_minute = true;
            has_second = style != "short";
            style_zone = match style {
                "full" => Some("long"),
                "long" => Some("short"),
                _ => None,
            };
        }
        if period.is_some() && (!has_hour || self.twelve()) {
            key.push('B')
        }
        if has_hour {
            key.push(if self.twelve() { 'h' } else { 'H' })
        }
        if has_minute {
            key.push('m')
        }
        if has_second {
            key.push('s')
        }
        if let Some(style) = self.time_style
            && let Some(pat) = self
                .settings
                .locale
                .lookup(&format!("gregory/time/{style}/"))
            && pat.contains(['h', 'K']) == self.twelve()
        {
            return (key, pat.into());
        }
        let mut pat = lookup(&key).map(str::to_owned).unwrap_or_else(|| {
            let mut values = Vec::new();
            if has_hour {
                values.push(if self.twelve() { "h" } else { "HH" })
            }
            if has_minute {
                values.push(if has_hour || has_second { "mm" } else { "m" })
            }
            if has_second {
                values.push(if has_hour || has_minute { "ss" } else { "s" })
            }
            let mut text = values.join(":");
            if key.contains('B') || has_hour && self.twelve() {
                if !text.is_empty() {
                    text.push('\u{202f}')
                }
                text.push(if key.contains('B') { 'B' } else { 'a' });
            }
            text
        });
        if let Some(n) = fraction {
            let digits = "S".repeat(n.parse().unwrap_or(1));
            if let Some(after) = pat.rfind('s').map(|i| i + 1) {
                pat.insert_str(
                    after,
                    &format!("{}{}", self.settings.symbols("decimal", "."), digits),
                )
            } else if pat.is_empty() {
                pat = digits
            } else {
                pat.push_str(&format!(
                    ":{}{}",
                    if has_minute { "00." } else { "" },
                    digits
                ))
            }
        }
        if let Some(name) = zone.or(style_zone) {
            if !pat.is_empty() {
                pat.push(' ')
            }
            pat.push_str(match name {
                "long" | "longOffset" | "longGeneric" => "zzzz",
                _ => "z",
            })
        }
        (key, pat)
    }
    pub(super) fn adjust(&self, tokens: &mut [Token]) {
        for token in tokens {
            let Token::Field(c, n) = token else { continue };
            let slot = field(*c);
            if slot == 6 {
                *c = match self.cycle {
                    "h11" => 'K',
                    "h12" => 'h',
                    "h24" => 'k',
                    _ => 'H',
                };
            }
            let Some(request) = self.fields[slot] else {
                continue;
            };
            match slot {
                0 | 1 | 5 => *n = width(request),
                2 if *c != 'U' => *n = width(request),
                3 if self.calendar == "hebrew" && *n >= 3 => *n = width(request).max(3),
                3 if *n >= 3 => *n = width(request),
                3 | 4 | 6..=8 if request == "2-digit" => *n = 2,
                9 => *n = request.parse().unwrap_or(1),
                _ => {}
            }
        }
    }
    pub(super) fn select_pattern(&mut self) -> Pattern {
        let (date_key, d) = self.select_date();
        let (time_key, t) = self.select_time();
        let amount = self.date_style.unwrap_or_else(|| match self.fields[3] {
            Some("long") if self.fields[0].is_some() => "full",
            Some("long") => "long",
            Some("short") => "medium",
            _ => "short",
        });
        let loc = self.settings.locale;
        let glue = loc
            .lookup(&format!("gregory/dateTime/{amount}/atTime"))
            .or_else(|| loc.lookup(&format!("gregory/dateTime/{amount}/")))
            .unwrap_or("{1}, {0}");
        let joined = if d.is_empty() {
            t.clone()
        } else if t.is_empty() {
            d.clone()
        } else {
            glue.replace("{1}", &d).replace("{0}", &t)
        };
        let mut tokens = parse(&joined);
        let mut date = parse(&d);
        let mut time = parse(&t);
        self.adjust(&mut tokens);
        self.adjust(&mut date);
        self.adjust(&mut time);
        if self.date_style.is_none() && self.time_style.is_none() {
            for token in &tokens {
                if let Token::Field(c, w) = *token {
                    let slot = field(c);
                    if matches!(slot,2..=4|6..=8) && c != 'U' {
                        self.fields[slot] = Some(style(c, w))
                    }
                }
            }
        }
        Pattern {
            tokens,
            date,
            time,
            date_key,
            time_key,
            glue: glue.to_owned(),
        }
    }
}
