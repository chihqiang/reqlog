/// 将字符下标转换为字节下标；越界时返回字符串末尾。
fn byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(index, _)| index)
}

/// 在字符光标位置插入单个字符并推进光标。
pub(crate) fn insert_char_at(text: &mut String, cursor: &mut usize, character: char) {
    let index = byte_index(text, *cursor);
    text.insert(index, character);
    *cursor += 1;
}

/// 在字符光标位置插入文本并推进光标。
pub(crate) fn insert_at(text: &mut String, cursor: &mut usize, inserted: &str) {
    let index = byte_index(text, *cursor);
    text.insert_str(index, inserted);
    *cursor += inserted.chars().count();
}

/// 删除光标前一个字符并后退光标。
pub(crate) fn delete_char_before(text: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let end = byte_index(text, *cursor);
    let start = byte_index(text, *cursor - 1);
    text.replace_range(start..end, "");
    *cursor -= 1;
}

/// 删除光标当前位置的字符。
pub(crate) fn delete_char_at(text: &mut String, cursor: &mut usize) {
    let start = byte_index(text, *cursor);
    if start >= text.len() {
        return;
    }
    let end = byte_index(text, *cursor + 1);
    text.replace_range(start..end, "");
}

/// 删除光标前的一个词（以空白分隔）。
pub(crate) fn delete_word_before(text: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let characters = text.chars().collect::<Vec<_>>();
    let mut start = *cursor;
    while start > 0 && characters[start - 1].is_whitespace() {
        start -= 1;
    }
    while start > 0 && !characters[start - 1].is_whitespace() {
        start -= 1;
    }
    let start_byte = byte_index(text, start);
    let end_byte = byte_index(text, *cursor);
    text.replace_range(start_byte..end_byte, "");
    *cursor = start;
}
