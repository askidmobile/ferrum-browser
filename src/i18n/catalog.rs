//! Dispatch table mapping each [`Language`] variant to its static [`Strings`] catalog.

use super::{locales, Language, Strings};

pub(super) fn strings(lang: Language) -> &'static Strings {
    match lang {
        Language::En => &locales::en::STRINGS,
        Language::Ru => &locales::ru::STRINGS,
        // Wave 2B replaces each temporary English fallback below with `&locales::<lang>::STRINGS`.
        Language::Ar => &locales::en::STRINGS,
        Language::Az => &locales::en::STRINGS,
        Language::Be => &locales::en::STRINGS,
        Language::Bg => &locales::en::STRINGS,
        Language::Cs => &locales::en::STRINGS,
        Language::Da => &locales::en::STRINGS,
        Language::De => &locales::en::STRINGS,
        Language::El => &locales::en::STRINGS,
        Language::Es => &locales::en::STRINGS,
        Language::Fi => &locales::en::STRINGS,
        Language::Fr => &locales::en::STRINGS,
        Language::Id => &locales::en::STRINGS,
        Language::It => &locales::en::STRINGS,
        Language::Ja => &locales::en::STRINGS,
        Language::Ka => &locales::en::STRINGS,
        Language::Kk => &locales::en::STRINGS,
        Language::Ko => &locales::en::STRINGS,
        Language::Ky => &locales::en::STRINGS,
        Language::Nb => &locales::en::STRINGS,
        Language::Nl => &locales::en::STRINGS,
        Language::Pl => &locales::en::STRINGS,
        Language::Pt => &locales::en::STRINGS,
        Language::Ro => &locales::en::STRINGS,
        Language::RoMd => &locales::en::STRINGS,
        Language::Sv => &locales::en::STRINGS,
        Language::Tg => &locales::en::STRINGS,
        Language::Th => &locales::en::STRINGS,
        Language::Tr => &locales::en::STRINGS,
        Language::Tt => &locales::en::STRINGS,
        Language::Uk => &locales::en::STRINGS,
        Language::Uz => &locales::en::STRINGS,
        Language::Vi => &locales::en::STRINGS,
        Language::ZhCn => &locales::en::STRINGS,
        Language::ZhTw => &locales::en::STRINGS,
    }
}
