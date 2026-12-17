//! Dispatch table mapping each [`Language`] variant to its static [`Strings`] catalog.

use super::{Language, Strings, locales};

pub(super) fn strings(lang: Language) -> &'static Strings {
    match lang {
        Language::En => &locales::en::STRINGS,
        Language::Ar => &locales::ar::STRINGS,
        Language::Az => &locales::az::STRINGS,
        Language::Be => &locales::be::STRINGS,
        Language::Bg => &locales::bg::STRINGS,
        Language::Cs => &locales::cs::STRINGS,
        Language::Da => &locales::da::STRINGS,
        Language::De => &locales::de::STRINGS,
        Language::El => &locales::el::STRINGS,
        Language::Es => &locales::es::STRINGS,
        Language::Fi => &locales::fi::STRINGS,
        Language::Fr => &locales::fr::STRINGS,
        Language::Id => &locales::id::STRINGS,
        Language::It => &locales::it::STRINGS,
        Language::Ja => &locales::ja::STRINGS,
        Language::Ka => &locales::ka::STRINGS,
        Language::Kk => &locales::kk::STRINGS,
        Language::Ko => &locales::ko::STRINGS,
        Language::Ky => &locales::ky::STRINGS,
        Language::Nb => &locales::nb::STRINGS,
        Language::Nl => &locales::nl::STRINGS,
        Language::Pl => &locales::pl::STRINGS,
        Language::Pt => &locales::pt::STRINGS,
        Language::Ro => &locales::ro::STRINGS,
        Language::RoMd => &locales::ro_md::STRINGS,
        Language::Ru => &locales::ru::STRINGS,
        Language::Sv => &locales::sv::STRINGS,
        Language::Tg => &locales::tg::STRINGS,
        Language::Th => &locales::th::STRINGS,
        Language::Tr => &locales::tr::STRINGS,
        Language::Tt => &locales::tt::STRINGS,
        Language::Uk => &locales::uk::STRINGS,
        Language::Uz => &locales::uz::STRINGS,
        Language::Vi => &locales::vi::STRINGS,
        Language::ZhCn => &locales::zh_cn::STRINGS,
        Language::ZhTw => &locales::zh_tw::STRINGS,
    }
}
