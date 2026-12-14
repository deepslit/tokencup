//! The system's display language, used until the user picks one in Tokencup.

#[cfg(windows)]
pub(crate) fn system_is_chinese() -> bool {
    // The low ten bits hold the language without its region. 4 is Chinese.
    unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() & 0x3ff == 4 }
}

#[cfg(target_os = "macos")]
pub(crate) fn system_is_chinese() -> bool {
    use core_foundation::array::CFArray;
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;

    // Programs opened from the Finder have no LANG variable.
    let languages = unsafe {
        let list = core_foundation_sys::locale::CFLocaleCopyPreferredLanguages();
        if list.is_null() {
            return false;
        }
        CFArray::<CFString>::wrap_under_create_rule(list)
    };
    languages
        .get(0)
        .is_some_and(|language| is_chinese(&language.to_string()))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn system_is_chinese() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .is_some_and(|language| is_chinese(&language))
}

#[cfg(any(not(windows), test))]
fn is_chinese(language: &str) -> bool {
    language
        .split(['-', '_', '.', '@'])
        .next()
        .is_some_and(|code| code.eq_ignore_ascii_case("zh"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_chinese_locales() {
        for language in ["zh-Hans-CN", "zh_CN.UTF-8", "zh", "ZH-TW"] {
            assert!(is_chinese(language), "{language}");
        }
        for language in ["en_US.UTF-8", "C.UTF-8", "ja-JP", "zha", ""] {
            assert!(!is_chinese(language), "{language}");
        }
        system_is_chinese();
    }
}
