//! Inherit computed custom properties without copying an entire theme onto
//! every DOM node, line fragment and text run. Each declaring element owns
//! only the values that it changes. Substitution precedes inheritance.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Default, Debug)]
pub struct CustomProperties(Option<Arc<Scope>>);
#[derive(Debug)]
struct Scope {
    inherited: CustomProperties,
    values: HashMap<String, Option<String>>,
}
impl CustomProperties {
    pub fn get(&self, key: &str) -> Option<&str> {
        let mut head = self;
        while let Some(frame) = &head.0 {
            if let Some(value) = frame.values.get(key) {
                return value.as_deref();
            }
            head = &frame.inherited;
        }
        None
    }

    pub(crate) fn cascade<'a>(&mut self, declarations: impl Iterator<Item = (&'a str, &'a str)>) {
        let mut raw = HashMap::new();
        for (key, value) in declarations {
            if value.eq_ignore_ascii_case("unset") || value.eq_ignore_ascii_case("inherit") {
                raw.remove(key);
            } else {
                raw.insert(key, value);
            }
        }
        if raw.is_empty() {
            return;
        }
        let mut resolver = Resolver {
            inherited: self,
            raw: &raw,
            values: HashMap::with_capacity(raw.len()),
            path: Vec::new(),
            cycles: HashSet::new(),
            remaining: 4 * 1024 * 1024,
        };
        for &key in raw.keys() {
            resolver.resolve(key);
        }
        let values = resolver.values;
        self.0 = Some(Arc::new(Scope {
            inherited: self.clone(),
            values,
        }));
    }

    pub fn substitute<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if !has_var_fn(input) {
            return Cow::Borrowed(input);
        }
        Cow::Owned(expand(input, &|name| self.get(name), 0).unwrap_or_default())
    }
}

struct Resolver<'a, 'b> {
    inherited: &'b CustomProperties,
    raw: &'b HashMap<&'a str, &'a str>,
    values: HashMap<String, Option<String>>,
    path: Vec<&'a str>,
    cycles: HashSet<&'a str>,
    remaining: usize,
}
impl<'a> Resolver<'a, '_> {
    fn resolve(&mut self, key: &'a str) {
        if self.values.contains_key(key) {
            return;
        }
        let Some(&input) = self.raw.get(key) else {
            return;
        };
        if let Some(n) = self.path.iter().position(|&v| v == key) {
            self.cycles.extend(self.path[n..].iter().copied());
            return;
        }
        if self.path.len() >= 64 || self.remaining == 0 || input.eq_ignore_ascii_case("initial") {
            self.values.insert(key.to_owned(), None);
            return;
        }
        self.path.push(key);
        // A dependency in a fallback participates in the cycle even when
        // the first argument has a value of its own.
        let mut rest = input;
        while let Some((_, tail)) = next_var(rest) {
            let name = tail.split([',', ')']).next().unwrap_or_default().trim();
            if name.starts_with("--") {
                self.resolve(name);
            }
            rest = tail;
        }
        self.path.pop();
        let value = if self.cycles.contains(key) || input.len() > self.remaining {
            None
        } else if !has_var_fn(input) {
            Some(input.to_owned())
        } else {
            expand(
                input,
                &|name| {
                    if let Some(v) = self.values.get(name) {
                        v.as_deref()
                    } else {
                        self.inherited.get(name)
                    }
                },
                0,
            )
        };
        self.remaining = self
            .remaining
            .saturating_sub(value.as_ref().map_or(0, String::len));
        self.values.insert(key.to_owned(), value);
    }
}
fn has_var_fn(text: &str) -> bool {
    text.as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"var("))
}
fn next_var(text: &str) -> Option<(&str, &str)> {
    if !has_var_fn(text) {
        return None;
    }
    let mut quote = None;
    let mut escape = false;
    for (i, c) in text.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if c == '\\' {
            escape = true;
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            continue;
        }
        if matches!(c, 'v' | 'V')
            && text.len() >= i + 4
            && text[i..i + 4].eq_ignore_ascii_case("var(")
            && !text[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Some((&text[..i], &text[i + 4..]));
        }
    }
    None
}
fn expand<'a>(mut text: &str, get: &impl Fn(&str) -> Option<&'a str>, depth: u8) -> Option<String> {
    const MAX: usize = 4 * 1024 * 1024;
    if depth > 32 || text.len() > MAX {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    while let Some((before, tail)) = next_var(text) {
        out.push_str(before);
        let mut nested = 0usize;
        let mut quote = None;
        let mut escape = false;
        let end = tail.char_indices().find_map(|(i, c)| {
            if escape {
                escape = false;
                return None;
            }
            if c == '\\' {
                escape = true;
                return None;
            }
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
                return None;
            }
            match c {
                '\'' | '"' => quote = Some(c),
                '(' => nested += 1,
                ')' if nested == 0 => return Some(i),
                ')' => nested -= 1,
                _ => {}
            }
            None
        })?;
        let inner = tail[..end].trim();
        text = &tail[end + 1..];
        let (key, fallback) = inner
            .split_once(',')
            .map(|(k, v)| (k.trim(), Some(v.trim())))
            .unwrap_or((inner, None));
        if !key.starts_with("--") {
            return None;
        }
        if let Some(value) = get(key) {
            if value.len() + out.len() > MAX {
                return None;
            }
            out.push_str(value);
        } else {
            out.push_str(&expand(fallback?, get, depth + 1)?);
        }
        if out.len() > MAX {
            return None;
        }
    }
    if out.len() + text.len() > MAX {
        return None;
    }
    out.push_str(text);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_sharing_dependency_cycles_and_fallbacks() {
        let mut parent = CustomProperties::default();
        parent.cascade(
            [
                ("--one", "red"),
                ("--two", "var(--one)"),
                ("--a", "var(--b)"),
                ("--b", "var(--one, var(--a))"),
            ]
            .into_iter(),
        );
        let mut child = parent.clone();
        assert!(Arc::ptr_eq(
            parent.0.as_ref().unwrap(),
            child.0.as_ref().unwrap()
        ));
        child.cascade([("--one", "blue"), ("--three", "var(--two, pink)")].into_iter());
        assert_eq!(
            child.substitute("var(--one) var(--three) var(--a, var(--b, green))"),
            "blue red green"
        );
        assert_eq!(
            parent.substitute("'var(--one)' var(--one)"),
            "'var(--one)' red"
        );
        assert_eq!(child.get("--b"), None);
    }

    #[test]
    fn large_data_uri_custom_property_above_64kib_expands() {
        let mut props = CustomProperties::default();
        let payload = format!("url(data:image/png;base64,{})", "A".repeat(96 * 1024));
        props.cascade([("--sprite", payload.as_str())].into_iter());
        let expanded = props.substitute("var(--sprite)");
        assert_eq!(expanded, payload);
    }
}
