use super::{
    pattern::{self, Token},
    *,
};
pub(super) struct Moment {
    pub epoch: i64,
    pub offset: zones::Offset,
    pub fields: [i64; 7],
    pub weekday: usize,
    pub cal: calendar::Date,
}
fn width(n: usize) -> &'static str {
    match n {
        4 => "wide",
        5 => "narrow",
        _ => "abbreviated",
    }
}
fn day_period(locale: Locale, minute: i64, second: i64) -> &'static str {
    let rules = locale.rule("period").unwrap_or("");
    for rule in rules.split_ascii_whitespace() {
        let mut parts = rule.split('/');
        let first = parts
            .next()
            .and_then(|n| n.parse::<i64>().ok())
            .unwrap_or(0);
        let last = parts
            .next()
            .and_then(|n| n.parse::<i64>().ok())
            .unwrap_or(0);
        let period = parts.next().unwrap_or("");
        if if first == last {
            minute == first && second == 0 && period != "midnight"
        } else if first < last {
            (first..last).contains(&minute)
        } else {
            minute >= first || minute < last
        } {
            return period;
        }
    }
    if minute < 720 { "am" } else { "pm" }
}
fn meta_zone(name: &str, epoch: i64) -> Option<&'static str> {
    for mapping in ROOT.lookup(&format!("meta/{name}"))?.split_whitespace() {
        let mut items = mapping.split('/');
        let start = items.next()?.parse::<i64>().unwrap_or(i64::MIN);
        let end = items.next()?.parse::<i64>().unwrap_or(i64::MAX);
        if (start..end).contains(&epoch) {
            return items.next();
        }
    }
    None
}
impl Format {
    pub(super) fn moment(&self, rt: &mut JsRuntime, t: f64) -> Result<Moment, JsVal> {
        let epoch = (t as i64).div_euclid(1000);
        let offset = self.zone.offset(epoch);
        let wall = t + offset.seconds as f64 * 1000.;
        let cal = calendar::convert((wall as i64).div_euclid(86400000), self.calendar)
            .ok_or_else(|| rt.throw_str("RangeError: date outside supported calendar range"))?;
        Ok(Moment {
            epoch,
            offset,
            fields: date::fields(wall),
            weekday: date::weekday(wall) as usize,
            cal,
        })
    }
    fn zone_text(&self, date: &Moment, len: usize) -> String {
        let loc = self.settings.locale;
        let style = self.fields[10].unwrap_or(if len >= 4 { "long" } else { "short" });
        let long = style.starts_with("long");
        let size = if long { "long" } else { "short" };
        let zone = if self.display_zone == "UTC" {
            "Etc/UTC"
        } else {
            &self.display_zone
        };
        if !style.ends_with("Offset") {
            let generic = style.ends_with("Generic");
            let form = if generic {
                "generic"
            } else if date.offset.daylight {
                "daylight"
            } else {
                "standard"
            };
            let read = |name: &str, what: &str| loc.lookup(&format!("tz/{name}/{size}/{what}"));
            let meta = meta_zone(zone, date.epoch);
            if let Some(name) = read(zone, form).or_else(|| meta.and_then(|m| read(m, form))) {
                return name.into();
            }
            if generic
                && let Some((_, city)) = zone.rsplit_once('/')
                && !zone.starts_with("Etc/")
            {
                let city = loc
                    .lookup(&format!("tz/{zone}/city"))
                    .unwrap_or(city)
                    .replace('_', " ");
                return loc
                    .lookup("regionFormat")
                    .unwrap_or("{0} Time")
                    .replace("{0}", &city);
            }
        }
        let offset = date.offset.seconds;
        if offset == 0 {
            return loc.lookup("gmtZeroFormat").unwrap_or("GMT").into();
        }
        let (h, m) = (offset.abs() / 3600, offset.abs() / 60 % 60);
        let raw = loc.lookup("hourFormat").unwrap_or("+HH:mm;-HH:mm");
        let raw = raw
            .split(';')
            .nth(usize::from(offset < 0))
            .unwrap_or(if offset < 0 { "-HH:mm" } else { "+HH:mm" });
        let hour = if long {
            format!("{h:02}")
        } else {
            h.to_string()
        };
        let minutes = format!("{m:02}");
        let raw = if m == 0 && !long {
            raw.trim_end_matches('m').trim_end_matches([':', '.', '٫'])
        } else {
            raw
        };
        let time = raw
            .replace("HH", &hour)
            .replace('H', &hour)
            .replace("mm", &minutes);
        loc.lookup("gmtFormat")
            .unwrap_or("GMT{0}")
            .replace("{0}", &self.settings.translate(&time))
    }
    fn named_month(&self, c: char, n: usize, date: &Moment) -> String {
        let mo = date.cal.month;
        let loc = self.settings.locale;
        let calendar = match self.calendar {
            "iso8601" | "buddhist" | "roc" | "japanese" => "gregory",
            "dangi" => "chinese",
            "ethioaa" => "ethiopic",
            "islamic-civil" | "islamic-tbla" | "islamic-umalqura" => "islamic",
            other => other,
        };
        let context = if c == 'L' { "s" } else { "f" };
        let leap = if calendar == "hebrew" && date.cal.leap {
            "-leap"
        } else {
            ""
        };
        let mut val = None;
        if n >= 3 {
            for w in [width(n), "wide", "abbreviated"] {
                for k in [context, "f"] {
                    if let Some(v) = loc.lookup(&format!("{calendar}/month/{k}/{w}/{mo}{leap}")) {
                        val = Some(v.to_owned());
                        break;
                    }
                }
                if val.is_some() {
                    break;
                }
            }
        }
        let text = val.unwrap_or_else(|| self.digits(mo, n));
        if date.cal.leap && calendar == "chinese" {
            let (kind, width) = if n < 3 {
                ("numeric", "all")
            } else {
                ("format", width(n))
            };
            loc.lookup(&format!("chinese/leap/{kind}/{width}"))
                .or_else(|| loc.lookup("chinese/leap/format/wide"))
                .unwrap_or("{0}bis")
                .replace("{0}", &text)
        } else {
            text
        }
    }
    fn era(&self, code: usize, n: usize) -> String {
        let kind = match n {
            5 => "eraNarrow",
            4 => "eraNames",
            _ => "eraAbbr",
        };
        let cal = match self.calendar {
            "japanese" if code < 2 => "gregory",
            "iso8601" => "gregory",
            "islamic-civil" | "islamic-tbla" | "islamic-umalqura" => "islamic",
            c => c,
        };
        for k in [kind, "eraAbbr", "eraNames"] {
            if let Some(name) = self.settings.locale.lookup(&format!("{cal}/{k}/{code}")) {
                return name.into();
            }
        }
        format!("ERA{code}")
    }
    fn digits(&self, value: i64, n: usize) -> String {
        let raw = if n == 2 {
            format!("{:02}", value.rem_euclid(100))
        } else {
            value.to_string()
        };
        self.settings.translate(&raw)
    }
    pub(super) fn component(&self, c: char, n: usize, date: &Moment) -> (&'static str, String) {
        const DAY: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
        let key = if c == 'S' {
            "fractionalSecond"
        } else {
            FIELDS[pattern::field(c)]
        };
        let locale = self.settings.locale;
        let [_, _, _, hour, minute, second, ms] = date.fields;
        let y = date.cal.year;
        let val = match c {
            'E' | 'c' | 'e' => {
                let day = DAY[date.weekday];
                let read = |context: &str| {
                    locale.lookup(&format!("gregory/day/{context}/{}/{day}", width(n)))
                };
                let value = if c == 'c' { read("s") } else { None };
                value
                    .or_else(|| read("f"))
                    .or_else(|| locale.lookup(&format!("gregory/day/f/abbreviated/{day}")))
                    .unwrap_or(day)
                    .into()
            }
            'G' => self.era(date.cal.era, n),
            'U' => {
                let pos = (y - 4).rem_euclid(60) + 1;
                let name = locale
                    .lookup(&format!("{}/yearName/{pos}", self.calendar))
                    .or_else(|| locale.lookup(&format!("chinese/yearName/{pos}")));
                return (
                    "yearName",
                    name.map_or_else(|| self.digits(pos, 1), str::to_owned),
                );
            }
            'y' | 'r' | 'u' | 'Y' if matches!(self.calendar, "chinese" | "dangi") => {
                return ("relatedYear", self.digits(y, n));
            }
            'y' | 'r' | 'u' | 'Y' => self.digits(y, n),
            'M' | 'L' => self.named_month(c, n, date),
            'd' => self.digits(date.cal.day, n),
            'H' => self.digits(hour, n),
            'h' => self.digits((hour + 11) % 12 + 1, n),
            'K' => self.digits(hour % 12, n),
            'k' => self.digits(if hour == 0 { 24 } else { hour }, n),
            'm' => self.digits(minute, n),
            's' => self.digits(second, n),
            'S' => self.settings.translate(&format!("{ms:03}")[..n.min(3)]),
            'a' | 'b' | 'B' => {
                let normal = if hour < 12 { "am" } else { "pm" };
                let period = if c == 'a' {
                    normal
                } else {
                    day_period(locale, hour * 60 + minute, second)
                };
                let read =
                    |p: &str, w: &str| locale.lookup(&format!("gregory/dayPeriod/f/{w}/{p}"));
                read(period, width(n))
                    .or_else(|| read(period, "wide"))
                    .or_else(|| read(period, "abbreviated"))
                    .or_else(|| read(normal, "abbreviated"))
                    .unwrap_or(normal)
                    .to_owned()
            }
            _ => self.zone_text(date, n),
        };
        (key, val)
    }
    pub(super) fn render(&self, tokens: &[Token], date: &Moment) -> Parts {
        let mut parts = Parts::default();
        for tok in tokens {
            match tok {
                Token::Text(text) => parts.put("literal", text),
                Token::Field(c, n) => {
                    let (key, v) = self.component(*c, *n, date);
                    parts.put(key, v)
                }
            }
        }
        parts
    }
}
