//! Referrer Policy. Recompute for each redirect from the already reduced
//! referrer so that a subsequent hop cannot recover a dropped path.
use crate::Url;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferrerPolicy {
    #[default]
    StrictOriginWhenCrossOrigin,
    NoReferrer,
    NoReferrerWhenDowngrade,
    Origin,
    OriginWhenCrossOrigin,
    SameOrigin,
    StrictOrigin,
    UnsafeUrl,
}

impl ReferrerPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StrictOriginWhenCrossOrigin => "strict-origin-when-cross-origin",
            Self::NoReferrer => "no-referrer",
            Self::NoReferrerWhenDowngrade => "no-referrer-when-downgrade",
            Self::Origin => "origin",
            Self::OriginWhenCrossOrigin => "origin-when-cross-origin",
            Self::SameOrigin => "same-origin",
            Self::StrictOrigin => "strict-origin",
            Self::UnsafeUrl => "unsafe-url",
        }
    }

    pub fn parse(input: &str) -> Option<Self> {
        input
            .split(',')
            .rev()
            .find_map(|s| match s.trim().to_ascii_lowercase().as_str() {
                "strict-origin-when-cross-origin" => Some(Self::StrictOriginWhenCrossOrigin),
                "no-referrer" => Some(Self::NoReferrer),
                "no-referrer-when-downgrade" => Some(Self::NoReferrerWhenDowngrade),
                "origin" => Some(Self::Origin),
                "origin-when-cross-origin" => Some(Self::OriginWhenCrossOrigin),
                "same-origin" => Some(Self::SameOrigin),
                "strict-origin" => Some(Self::StrictOrigin),
                "unsafe-url" => Some(Self::UnsafeUrl),
                _ => None,
            })
    }
    pub fn apply(self, source: &Url, target: &Url) -> Option<Url> {
        if !matches!(source.scheme.as_str(), "http" | "https")
            || !matches!(target.scheme.as_str(), "http" | "https")
        {
            return None;
        }
        let downgrade = source.is_https() && !target.is_https();
        let same = source.same_origin(target);
        let origin_only = match self {
            Self::NoReferrer => return None,
            Self::SameOrigin if !same => return None,
            Self::StrictOrigin
            | Self::StrictOriginWhenCrossOrigin
            | Self::NoReferrerWhenDowngrade
                if downgrade =>
            {
                return None;
            }
            Self::StrictOrigin | Self::Origin => true,
            Self::OriginWhenCrossOrigin | Self::StrictOriginWhenCrossOrigin => !same,
            Self::NoReferrerWhenDowngrade | Self::UnsafeUrl | Self::SameOrigin => false,
        };
        let mut url = source.clone();
        url.clear_credentials();
        url.fragment = None;
        if origin_only || url.to_string().len() > 4096 {
            url.path = "/".into();
            url.query = None;
        }
        Some(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn referrer_drops_fragments_and_downgrade_and_never_recovers_data() {
        let page = Url::parse("https://user:pass@store.test/item?name=x#fragment").unwrap();
        let cross = Url::parse("https://static.test/photo").unwrap();
        let to_http = Url::parse("http://store.test/page").unwrap();
        let policy = ReferrerPolicy::default();
        assert_eq!(
            policy.apply(&page, &page).unwrap().to_string(),
            "https://store.test/item?name=x"
        );
        let reduced = policy.apply(&page, &cross).unwrap();
        assert_eq!(reduced.to_string(), "https://store.test/");
        assert_eq!(policy.apply(&reduced, &page).unwrap(), reduced);
        assert_eq!(policy.apply(&page, &to_http), None);
        assert_eq!(
            policy.apply(&Url::parse("file:///test.html").unwrap(), &cross),
            None
        );
        assert_eq!(
            ReferrerPolicy::parse("origin, unknown, No-Referrer")
                .unwrap()
                .apply(&page, &page),
            None
        );
    }
}
