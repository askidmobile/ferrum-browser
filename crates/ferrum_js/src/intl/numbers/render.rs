use super::{round::Input, *};

fn split_pattern(pattern: &str) -> (&str, &str) {
    let Some(start) = pattern.find(['#', '0']) else {
        return (pattern, "");
    };
    let end = pattern.rfind(['#', '0']).unwrap();
    (&pattern[..start], &pattern[end + 1..])
}
fn word(parts: &mut Parts, kind: &'static str, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        parts.put("literal", text);
        return;
    }
    parts.put("literal", &text[..text.len() - text.trim_start().len()]);
    parts.put(
        kind,
        trimmed
            .replace("''", "\u{1}")
            .replace('\'', "")
            .replace('\u{1}', "'"),
    );
    parts.put("literal", &text[text.trim_end().len()..]);
}
fn wrap(parts: Parts, pattern: &str, kind: &'static str) -> Parts {
    let mut out = Parts::default();
    if let Some((before, after)) = pattern.split_once("{0}") {
        word(&mut out, kind, before);
        out.0.extend(parts.0);
        word(&mut out, kind, after);
    } else {
        word(&mut out, kind, pattern)
    }
    out
}

impl Format {
    fn pattern(&self, form: &str, kind: &str, alt: &str) -> Option<&'static str> {
        let loc = self.settings.locale;
        loc.lookup(&format!("pat/{}/{form}/{kind}/{alt}", self.settings.system))
            .or_else(|| loc.lookup(&format!("pat/latn/{form}/{kind}/{alt}")))
    }
    fn compact_pattern(&self, power: i32, count: &str) -> Option<&'static str> {
        let locale = self.settings.locale;
        let find = |sys: &str, style: &str, cat: &str| {
            locale.lookup(&format!("cmp/{sys}/decimal/{style}/{power}/{cat}/"))
        };
        for sys in [self.settings.system.as_str(), "latn"] {
            for style in [self.compact, "short"] {
                if let Some(s) = find(sys, style, count).or_else(|| find(sys, style, "other")) {
                    return Some(s);
                }
            }
        }
        None
    }
    fn scale(&self, exponent: i32) -> (i32, i32) {
        match self.notation {
            "scientific" => (exponent, 0),
            "engineering" => (exponent.div_euclid(3) * 3, 0),
            "compact" if exponent >= 3 => {
                for power in (3..=exponent.min(18)).rev() {
                    if let Some(pat) = self.compact_pattern(power, "other") {
                        if pat == "0" {
                            return (0, 0);
                        }
                        let n = pat.bytes().filter(|c| *c == b'0').count().max(1);
                        return (power + 1 - n as i32, power);
                    }
                }
                (0, 0)
            }
            _ => (0, 0),
        }
    }
    fn decimal_parts(&self, text: &str) -> Parts {
        let mut parts = Parts::default();
        let (int, frac) = text.split_once('.').unwrap_or((text, ""));
        let padded;
        let int = if int.len() < self.integer {
            padded = format!("{int:0>width$}", width = self.integer);
            padded.as_str()
        } else {
            int
        };
        let s = &self.settings;
        let pattern = self
            .pattern("decimal", "standard", "")
            .unwrap_or("#,##0.###");
        let fields = pattern
            .split(['.', ';'])
            .next()
            .unwrap()
            .split(',')
            .collect::<Vec<_>>();
        let group1 = fields.last().unwrap().len().max(1);
        let group2 = if fields.len() > 2 {
            fields[fields.len() - 2].len().max(1)
        } else {
            group1
        };
        let min = match self.grouping {
            "min2" => 2,
            "always" => 1,
            _ => s
                .locale
                .lookup("minimumGroupingDigits")
                .and_then(|n| n.parse().ok())
                .unwrap_or(1),
        };
        let currency = self.style == "currency";
        let sign = s.symbols("group", ",");
        let separator = if currency {
            s.symbols("currencyGroup", sign)
        } else {
            sign
        };
        if fields.len() > 1 && self.grouping != "never" && int.len() >= group1 + min {
            let limit = int.len() - group1;
            let mut start = 0;
            let mut end = 1 + (limit - 1) % group2;
            while end <= limit {
                parts.put("integer", s.translate(&int[start..end]));
                parts.put("group", separator);
                start = end;
                end += group2;
            }
            parts.put("integer", s.translate(&int[limit..]));
        } else {
            parts.put("integer", s.translate(int));
        }
        if !frac.is_empty() {
            let sign = s.symbols("decimal", ".");
            parts.put(
                "decimal",
                if currency {
                    s.symbols("currencyDecimal", sign)
                } else {
                    sign
                },
            );
            parts.put("fraction", s.translate(frac));
        }
        parts
    }
    fn unit_pattern(&self, id: &str, cat: &str) -> Option<&'static str> {
        let find = |width: &str, count: &str| {
            self.settings
                .locale
                .lookup(&format!("unit/{width}/{id}/{count}"))
        };
        for width in [self.unit_display, "short", "long"] {
            if let Some(s) = find(width, cat).or_else(|| find(width, "other")) {
                return Some(s);
            }
        }
        None
    }
    fn unit_parts(&self, parts: Parts, cat: &str) -> Parts {
        if let Some(pattern) = self.unit_pattern(&self.unit, cat) {
            return wrap(parts, pattern, "unit");
        }
        if let Some((a, b)) = self.unit.split_once("-per-") {
            let top = self.unit_pattern(a, cat).unwrap_or("{0}");
            let end = self
                .unit_pattern(b, "one")
                .unwrap_or("{0}")
                .replace("{0}", "");
            let key = format!("unit/{}/per", self.unit_display);
            let pat = self
                .settings
                .locale
                .lookup(&key)
                .unwrap_or("{0}/{1}")
                .replace("{1}", end.trim())
                .replace("{0}", top);
            return wrap(parts, &pat, "unit");
        }
        wrap(parts, &format!("{{0}} {}", self.unit), "unit")
    }
    fn currency(&self, cat: &str) -> &str {
        let v = |kind: &str, alt: &str| {
            self.settings
                .locale
                .lookup(&format!("currency/{}/{kind}/{alt}", self.currency))
        };
        match self.currency_display {
            "code" => None,
            "name" => v("name", cat)
                .or_else(|| v("name", "other"))
                .or_else(|| v("name", "")),
            "narrowSymbol" => v("symbol", "narrow").or_else(|| v("symbol", "")),
            _ => v("symbol", ""),
        }
        .unwrap_or(&self.currency)
    }
    fn affix(&self, parts: &mut Parts, text: &str, currency: &str, positive: bool) {
        for c in text.chars() {
            match c {
                '¤' => parts.put("currency", currency),
                '%' => parts.put("percentSign", self.settings.symbols("percentSign", "%")),
                '-' if positive => parts.put("plusSign", self.settings.symbols("plusSign", "+")),
                '-' => parts.put("minusSign", self.settings.symbols("minusSign", "-")),
                '\'' => {}
                other => parts.put("literal", other.to_string()),
            }
        }
    }
    fn decorate(&self, parts: Parts, neg: bool, zero: bool, nan: bool, cat: &str) -> Parts {
        let show = match self.sign {
            "always" => true,
            "never" => false,
            "exceptZero" => !zero && !nan,
            "negative" => neg && !zero,
            _ => neg,
        };
        let monetary = self.style == "currency";
        let named = monetary && self.currency_display == "name";
        let currency = if monetary { self.currency(cat) } else { "" };
        let form = if self.style == "percent" {
            "percent"
        } else if monetary && !named {
            "currency"
        } else {
            "decimal"
        };
        let kind = if form == "currency" && self.accounting && neg && show {
            "accounting"
        } else {
            "standard"
        };
        let standard = self.pattern(form, "standard", "").unwrap_or("#,##0.###");
        let pattern = self.pattern(form, kind, "").unwrap_or(standard);
        let (pos, negative) = pattern.split_once(';').unwrap_or((pattern, ""));
        let mut out = Parts::default();
        let current = if show && !negative.is_empty() {
            negative
        } else {
            pos
        };
        if show && negative.is_empty() {
            self.affix(&mut out, "-", currency, !neg);
        }
        let (prefix, suffix) = split_pattern(current);
        self.affix(&mut out, prefix, currency, !neg);
        if prefix.ends_with('¤') && currency.ends_with(char::is_alphabetic) {
            out.put("literal", "\u{a0}")
        }
        out.0.extend(parts.0);
        if suffix.starts_with('¤') && currency.starts_with(char::is_alphabetic) {
            out.put("literal", "\u{a0}")
        }
        self.affix(&mut out, suffix, currency, !neg);
        if named {
            let loc = self.settings.locale;
            let pat = loc
                .lookup(&format!("currencyName/{cat}"))
                .or_else(|| loc.lookup("currencyName/other"))
                .unwrap_or("{0} {1}");
            return wrap(out, &pat.replace("{1}", currency), "currency");
        }
        if self.style == "unit" {
            return self.unit_parts(out, cat);
        }
        out
    }
    pub(super) fn scaled(&self, mut raw: Decimal, negative: bool) -> (String, Decimal, i32, i32) {
        let (mut shift, mut power) = self.scale(raw.exponent);
        let mut value = raw.clone();
        value.exponent -= shift;
        let (mut text, mut rounded) = self.rounded(value, negative);
        if !rounded.zero() && rounded.exponent + shift != raw.exponent {
            let new = self.scale(rounded.exponent + shift);
            if new != (shift, power) {
                (shift, power) = new;
                raw.exponent -= shift;
                (text, rounded) = self.rounded(raw, negative);
            }
        }
        (text, rounded, shift, power)
    }
    pub(in crate::intl) fn render(&self, input: Input) -> Parts {
        let (negative, mut raw) = match input {
            Input::Nan => {
                let mut p = Parts::default();
                p.put("nan", self.settings.symbols("nan", "NaN"));
                return self.decorate(p, false, false, true, "other");
            }
            Input::Infinite(neg) => {
                let mut p = Parts::default();
                p.put("infinity", self.settings.symbols("infinity", "∞"));
                return self.decorate(p, neg, false, false, "other");
            }
            Input::Real(neg, num) => (neg, num),
        };
        if self.style == "percent" && !raw.zero() {
            raw.exponent += 2
        }
        let (text, rounded, shift, power) = self.scaled(raw, negative);
        let cat = plural::select(self.settings.locale, "cardinal", &text, shift);
        let mut parts = self.decimal_parts(&text);
        if matches!(self.notation, "scientific" | "engineering") {
            parts.put(
                "exponentSeparator",
                self.settings.symbols("exponential", "E"),
            );
            if shift < 0 {
                parts.put("exponentMinusSign", self.settings.symbols("minusSign", "-"))
            }
            parts.put(
                "exponentInteger",
                self.settings.translate(&shift.abs().to_string()),
            );
        } else if power != 0
            && let Some(pat) = self.compact_pattern(power, cat)
        {
            let (pre, post) = split_pattern(pat);
            let mut out = Parts::default();
            word(&mut out, "compact", pre);
            if pat.contains('0') {
                out.0.extend(parts.0);
            }
            word(&mut out, "compact", post);
            parts = out;
        }
        self.decorate(parts, negative, rounded.zero(), false, cat)
    }
}
