//! Inherit computed custom properties without copying an entire theme onto
//! every DOM node, line fragment and text run. Each declaring element owns
//! only the values that it changes. Substitution precedes inheritance.
use crate::values::UnitContext;
use ferrum_html::RegisteredProperty;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

thread_local! {
    /// Names of custom properties consulted while computing one element's
    /// style (hash fingerprints only, collision-safe for invalidation).
    static VAR_TRACK: RefCell<Option<Vec<u64>>> = const { RefCell::new(None) };
}

pub(crate) fn collect_var_refs(raw: &str, out: &mut Vec<String>) {
    let mut rest = raw;
    while let Some((_, tail, is_env)) = next_substitution(rest) {
        let name = tail.split([',', ')']).next().unwrap_or_default().trim();
        if !is_env && name.starts_with("--") && !out.iter().any(|existing| existing == name) {
            out.push(name.to_owned());
        }
        rest = tail;
    }
}

pub fn name_hash(name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub(crate) fn begin_tracking() {
    VAR_TRACK.with(|cell| *cell.borrow_mut() = Some(Vec::new()));
}

pub(crate) fn end_tracking() -> Option<Box<[u64]>> {
    VAR_TRACK.with(|cell| {
        let mut names = cell.borrow_mut().take()?;
        if names.is_empty() {
            return None;
        }
        names.sort_unstable();
        names.dedup();
        Some(names.into_boxed_slice())
    })
}

fn record_use(name: &str) {
    if !name.starts_with("--") {
        return;
    }
    let h = name_hash(name);
    VAR_TRACK.with(|cell| {
        if let Some(names) = &mut *cell.borrow_mut() {
            names.push(h);
        }
    });
}

#[derive(Clone, Default, Debug)]
pub struct CustomProperties(Option<Arc<Scope>>);
impl PartialEq for CustomProperties {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                Arc::ptr_eq(a, b) || (a.values == b.values && a.inherited == b.inherited)
            }
            _ => false,
        }
    }
}
#[derive(Debug)]
struct Scope {
    inherited: CustomProperties,
    values: HashMap<String, Option<String>>,
}
impl CustomProperties {
    pub fn get(&self, key: &str) -> Option<&str> {
        record_use(key);
        let mut head = self;
        while let Some(frame) = &head.0 {
            if let Some(value) = frame.values.get(key) {
                return value.as_deref();
            }
            head = &frame.inherited;
        }
        None
    }

    /// True when `key` is set directly in `self`'s scope chain strictly
    /// below `ancestor`.
    pub fn has_own_since(&self, key: &str, ancestor: &CustomProperties) -> bool {
        let mut head = self;
        while let Some(frame) = &head.0 {
            if let Some(anc_frame) = &ancestor.0
                && Arc::ptr_eq(frame, anc_frame)
            {
                break;
            }
            if frame.values.contains_key(key) {
                return true;
            }
            head = &frame.inherited;
        }
        false
    }

    /// All custom property names visible in this scope chain.
    pub fn keys(&self) -> Vec<&str> {
        let mut out = Vec::new();
        let mut head = self;
        while let Some(frame) = &head.0 {
            out.extend(frame.values.keys().map(String::as_str));
            head = &frame.inherited;
        }
        out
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
        if !has_substitution(input) {
            return Cow::Borrowed(input);
        }
        Cow::Owned(expand(input, &|name| self.get(name), 0).unwrap_or_default())
    }

    /// Overrides one custom property for animation sampling without mutating
    /// the cached scope shared with other nodes.
    pub fn set(&mut self, key: &str, value: &str) {
        let mut values = HashMap::with_capacity(1);
        values.insert(key.to_owned(), Some(value.to_owned()));
        self.0 = Some(Arc::new(Scope {
            inherited: self.clone(),
            values,
        }));
    }

    pub fn apply_overrides(&mut self, overrides: &[(String, String)]) {
        if overrides.is_empty() {
            return;
        }
        let mut values = HashMap::with_capacity(overrides.len());
        for (k, v) in overrides {
            values.insert(k.clone(), Some(v.clone()));
        }
        self.0 = Some(Arc::new(Scope {
            inherited: self.clone(),
            values,
        }));
    }

    /// Applies `inherits` and `initial-value` rules for registered custom
    /// properties before this element's declarations are cascaded.
    pub fn apply_registered_inheritance(
        &mut self,
        registered: &[&RegisteredProperty],
        ctx: UnitContext,
    ) {
        if registered.is_empty() {
            return;
        }
        let mut values: HashMap<String, Option<String>> = HashMap::new();
        for reg in registered {
            if !reg.inherits {
                values.insert(reg.name.clone(), registered_initial(reg, ctx));
            } else if self.get(&reg.name).is_none() {
                if let Some(init) = registered_initial(reg, ctx) {
                    values.insert(reg.name.clone(), Some(init));
                }
            }
        }
        if !values.is_empty() {
            self.0 = Some(Arc::new(Scope {
                inherited: self.clone(),
                values,
            }));
        }
    }

    /// Cascades custom property declarations with registered-property syntax
    /// validation and computed-value resolution.
    pub fn cascade_registered<'a>(
        &mut self,
        declarations: impl Iterator<Item = (&'a str, &'a str)>,
        registered: &[&RegisteredProperty],
        parent: &CustomProperties,
        ctx: UnitContext,
    ) {
        if registered.is_empty() {
            self.cascade(declarations);
            return;
        }
        let mut raw: HashMap<String, String> = HashMap::new();
        let mut preset: HashMap<String, Option<String>> = HashMap::new();
        for (key, value) in declarations {
            let reg = registered
                .iter()
                .find(|r| r.name.as_str() == key)
                .copied();
            let Some(reg) = reg else {
                if value.eq_ignore_ascii_case("unset") || value.eq_ignore_ascii_case("inherit") {
                    raw.remove(key);
                } else {
                    raw.insert(key.to_owned(), value.to_owned());
                }
                continue;
            };
            let low = value.trim().to_ascii_lowercase();
            let computed = match low.as_str() {
                "initial" => Some(registered_initial(reg, ctx)),
                "inherit" => Some(inherited_registered(parent, reg, ctx)),
                "unset" | "revert" | "revert-layer" => Some(if reg.inherits {
                    inherited_registered(parent, reg, ctx)
                } else {
                    registered_initial(reg, ctx)
                }),
                _ => None,
            };
            if let Some(computed) = computed {
                raw.remove(key);
                preset.insert(key.to_owned(), computed);
            } else {
                preset.remove(key);
                raw.insert(key.to_owned(), value.trim().to_owned());
            }
        }
        if raw.is_empty() && preset.is_empty() {
            return;
        }
        let (mut values, preset) = {
            let mut resolver = RegisteredResolver {
                inherited: &*self,
                parent,
                raw,
                preset,
                registered,
                ctx,
                values: HashMap::new(),
                path: Vec::new(),
                cycles: HashSet::new(),
                remaining: 4 * 1024 * 1024,
            };
            let presets: Vec<(String, Option<String>)> = resolver
                .preset
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (k, v) in presets {
                resolver.values.insert(k, v);
            }
            let keys: Vec<String> = resolver.raw.keys().cloned().collect();
            for key in keys {
                resolver.resolve(&key);
            }
            (resolver.values, resolver.preset)
        };
        // Presets are already in `values`, but ensure every one is present
        // even if resolving borrowed over a raw declaration with the same name.
        for (k, v) in preset {
            values.entry(k).or_insert(v);
        }
        self.0 = Some(Arc::new(Scope {
            inherited: self.clone(),
            values,
        }));
    }
}

fn registered_initial(reg: &RegisteredProperty, ctx: UnitContext) -> Option<String> {
    reg.initial_value
        .as_deref()
        .and_then(|raw| crate::registered::compute_value(&reg.syntax, raw, ctx))
}

fn inherited_registered(
    parent: &CustomProperties,
    reg: &RegisteredProperty,
    ctx: UnitContext,
) -> Option<String> {
    parent
        .get(&reg.name)
        .map(str::to_owned)
        .or_else(|| registered_initial(reg, ctx))
}

fn invalid_registered_fallback(
    parent: &CustomProperties,
    reg: &RegisteredProperty,
    ctx: UnitContext,
) -> Option<String> {
    if reg.inherits {
        inherited_registered(parent, reg, ctx)
    } else {
        registered_initial(reg, ctx)
    }
}

struct RegisteredResolver<'b> {
    inherited: &'b CustomProperties,
    parent: &'b CustomProperties,
    raw: HashMap<String, String>,
    preset: HashMap<String, Option<String>>,
    registered: &'b [&'b RegisteredProperty],
    ctx: UnitContext,
    values: HashMap<String, Option<String>>,
    path: Vec<String>,
    cycles: HashSet<String>,
    remaining: usize,
}

impl RegisteredResolver<'_> {
    fn lookup(&self, name: &str) -> Option<&str> {
        if let Some(v) = self.values.get(name) {
            return v.as_deref();
        }
        if let Some(v) = self.preset.get(name) {
            return v.as_deref();
        }
        self.inherited.get(name)
    }

    fn resolve(&mut self, key: &str) {
        if self.values.contains_key(key) {
            return;
        }
        let Some(input) = self.raw.get(key).cloned() else {
            return;
        };
        if let Some(n) = self.path.iter().position(|v| v.as_str() == key) {
            let cycle: Vec<String> = self.path[n..].to_vec();
            self.cycles.extend(cycle);
            return;
        }
        if self.path.len() >= 64 || self.remaining == 0 || input.eq_ignore_ascii_case("initial") {
            self.values.insert(key.to_owned(), None);
            return;
        }
        self.path.push(key.to_owned());
        let mut rest = input.as_str();
        while let Some((_, tail, is_env)) = next_substitution(rest) {
            let name = tail.split([',', ')']).next().unwrap_or_default().trim();
            if !is_env && name.starts_with("--") && self.raw.contains_key(name) {
                self.resolve(name);
            }
            rest = tail;
        }
        self.path.pop();
        let base = if self.cycles.contains(key) || input.len() > self.remaining {
            None
        } else if !has_substitution(&input) {
            Some(input.clone())
        } else {
            let this: &Self = self;
            expand(&input, &|name| this.lookup(name), 0)
        };
        let computed = if let Some(reg) = self
            .registered
            .iter()
            .find(|r| r.name.as_str() == key)
            .copied()
        {
            match base
                .as_deref()
                .and_then(|v| crate::registered::compute_value(&reg.syntax, v, self.ctx))
            {
                Some(v) => Some(v),
                None => invalid_registered_fallback(self.parent, reg, self.ctx),
            }
        } else {
            base
        };
        self.remaining = self
            .remaining
            .saturating_sub(computed.as_ref().map_or(0, String::len));
        self.values.insert(key.to_owned(), computed);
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
        while let Some((_, tail, is_env)) = next_substitution(rest) {
            let name = tail.split([',', ')']).next().unwrap_or_default().trim();
            if !is_env && name.starts_with("--") {
                self.resolve(name);
            }
            rest = tail;
        }
        self.path.pop();
        let value = if self.cycles.contains(key) || input.len() > self.remaining {
            None
        } else if !has_substitution(input) {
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
fn has_substitution(text: &str) -> bool {
    text.as_bytes().windows(4).any(|w| {
        w[3] == b'(' && (w.eq_ignore_ascii_case(b"var(") || w.eq_ignore_ascii_case(b"env("))
    })
}
fn next_substitution(text: &str) -> Option<(&str, &str, bool)> {
    if !has_substitution(text) {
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
        if matches!(c, 'v' | 'V' | 'e' | 'E')
            && let Some(token) = text.as_bytes().get(i..i + 4)
            && (token.eq_ignore_ascii_case(b"var(") || token.eq_ignore_ascii_case(b"env("))
            && !text[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Some((&text[..i], &text[i + 4..], matches!(c, 'e' | 'E')));
        }
    }
    None
}

/// The desktop content viewport is rectangular and excludes window chrome.
/// Unknown environment variables use their CSS fallback, if supplied.
fn environment(name: &str) -> Option<&'static str> {
    let edge = name.strip_prefix("safe-area-inset-")
        .or_else(|| name.strip_prefix("safe-area-max-inset-"))?;
    matches!(edge, "top" | "right" | "bottom" | "left").then_some("0px")
}

fn expand<'a>(mut text: &str, get: &impl Fn(&str) -> Option<&'a str>, depth: u8) -> Option<String> {
    const MAX: usize = 4 * 1024 * 1024;
    if depth > 32 || text.len() > MAX {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    while let Some((before, tail, is_env)) = next_substitution(text) {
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
        let value = if is_env {
            environment(key)
        } else {
            if !key.starts_with("--") {
                return None;
            }
            get(key)
        };
        if let Some(value) = value {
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
    fn environment_values_and_nested_fallbacks_resolve_before_inheritance() {
        let mut vars = CustomProperties::default();
        vars.cascade([
            ("--safe", "env(safe-area-inset-left, 10px)"),
            ("--gap", "9px"),
            ("--fallback", "env(unknown, var(--gap))"),
            ("--invalid", "env(unknown)"),
        ].into_iter());
        assert_eq!(vars.substitute("max(22px, var(--safe))"), "max(22px, 0px)");
        assert_eq!(vars.substitute("var(--fallback) var(--invalid, 3px)"), "9px 3px");
        assert_eq!(vars.substitute("ENV(safe-area-max-inset-top)"), "0px");
        assert_eq!(vars.substitute("var(--missing, env(unknown, calc(5px + 2px)))"), "calc(5px + 2px)");
        assert_eq!(vars.substitute("v😀 'env(safe-area-inset-left)' var(--gap)"), "v😀 'env(safe-area-inset-left)' 9px");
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
