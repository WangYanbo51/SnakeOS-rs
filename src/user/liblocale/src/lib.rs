//! Allocation-free user-space locales. Each application owns its message IDs.
#![no_std]

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Locale {
    #[default]
    EnUs,
    ZhCn,
}

/// A named constant of this type identifies one message in an application's catalog.
#[derive(Clone, Copy)]
pub struct Message {
    pub en: &'static str,
    pub zh: Option<&'static str>,
}

impl Locale {
    pub fn parse(tag: &[u8]) -> Option<Self> {
        let tag = tag.strip_suffix(b".UTF-8").unwrap_or(tag);
        match tag {
            b"C" | b"en" | b"en_US" | b"en-US" => Some(Self::EnUs),
            b"zh" | b"zh_CN" | b"zh-CN" => Some(Self::ZhCn),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::EnUs => "en_US",
            Self::ZhCn => "zh_CN",
        }
    }

    pub fn get(self, msg: Message) -> &'static [u8] {
        match self {
            Self::EnUs => msg.en,
            Self::ZhCn => msg.zh.unwrap_or(msg.en),
        }
        .as_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_default() {
        assert_eq!(Locale::default(), Locale::EnUs);
        for locale in [Locale::EnUs, Locale::ZhCn] {
            assert_eq!(Locale::parse(locale.name().as_bytes()), Some(locale));
        }
        assert_eq!(Locale::parse(b"zh_CN.UTF-8"), Some(Locale::ZhCn));
        assert_eq!(Locale::parse(b"C"), Some(Locale::EnUs));
        assert_eq!(Locale::parse(b"zh_TW"), None);
        assert_eq!(Locale::parse(b""), None);
    }

    #[test]
    fn fallback_is_per_message() {
        let msg = Message {
            en: "hello",
            zh: Some("你好"),
        };
        assert_eq!(Locale::ZhCn.get(msg), "你好".as_bytes());
        assert_eq!(Locale::ZhCn.get(Message { zh: None, ..msg }), b"hello");
        assert_eq!(Locale::EnUs.get(msg), b"hello");
    }
}
