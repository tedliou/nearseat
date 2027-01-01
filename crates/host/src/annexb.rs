//! VideoToolbox 輸出的 NAL unit 前面是 4 個位元組的長度，Windows 的解碼器需要起始碼。
//! 兩者長度相同，可以直接在原本的緩衝區改寫。

pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// 把長度前綴改成起始碼。長度和資料不一致時回傳 `false`。
pub fn replace_lengths(mut data: &mut [u8]) -> bool {
    while !data.is_empty() {
        let Some((prefix, rest)) = data.split_first_chunk_mut::<4>() else {
            return false;
        };
        let length = u32::from_be_bytes(*prefix) as usize;
        if length > rest.len() {
            return false;
        }
        *prefix = START_CODE;
        data = &mut rest[length..];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_every_length_and_rejects_truncated_data() {
        let mut frame = [0, 0, 0, 2, 0x65, 0xAA, 0, 0, 0, 1, 0x41];
        assert!(replace_lengths(&mut frame));
        assert_eq!(frame, [0, 0, 0, 1, 0x65, 0xAA, 0, 0, 0, 1, 0x41]);

        assert!(!replace_lengths(&mut [0, 0, 0, 9, 0x65]));
    }
}
