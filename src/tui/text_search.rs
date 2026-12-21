/// 在 `haystack` 中从字节位置 `from` 起按 ASCII 大小写不敏感方式查找 `needle`。
///
/// 仅对 ASCII 字母忽略大小写，非 ASCII 字节原样比较；返回的下标总是 UTF-8 字符边界。
pub(crate) fn find_ascii_case_insensitive(
    haystack: &str,
    needle: &str,
    from: usize,
) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return (from <= haystack.len()).then_some(from);
    }
    if needle.len() > haystack.len() || from > haystack.len() - needle.len() {
        return None;
    }
    let last_start = haystack.len() - needle.len();
    (from..=last_start).find(|&start| {
        haystack[start..start + needle.len()]
            .iter()
            .zip(needle)
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
    })
}

/// 按 ASCII 大小写不敏感方式判断 `haystack` 是否包含 `needle`。
pub(crate) fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    find_ascii_case_insensitive(haystack, needle, 0).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ascii_matches_without_lowercasing_the_haystack() {
        assert_eq!(
            find_ascii_case_insensitive("Hello World", "world", 0),
            Some(6)
        );
        assert_eq!(find_ascii_case_insensitive("Hello World", "world", 7), None);
        assert_eq!(find_ascii_case_insensitive("a-b-a", "A", 1), Some(4));
        assert!(contains_ascii_case_insensitive("中文 Example", "example"));
        assert!(!contains_ascii_case_insensitive("中文", "example"));
        assert_eq!(find_ascii_case_insensitive("abc", "", 3), Some(3));
    }
}
