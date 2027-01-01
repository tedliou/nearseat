//! 把系統聲音轉換成傳輸格式。

use std::ptr::NonNull;

use nearseat_protocol::{AUDIO_CHANNELS, AudioFrame};
use objc2_core_media::CMSampleBuffer;

/// ScreenCaptureKit 提供 32 位元浮點數，左右聲道各自連續存放。完全靜音時回傳 `None`。
pub fn read(sample: &CMSampleBuffer) -> Option<Vec<u8>> {
    unsafe {
        let count = usize::try_from(sample.num_samples()).ok()?;
        let block = sample.data_buffer()?;
        let mut samples = vec![0f32; count * usize::from(AUDIO_CHANNELS)];
        let length = size_of_val(samples.as_slice());
        if count == 0 || block.data_length() != length {
            return None;
        }
        let target = NonNull::new(samples.as_mut_ptr().cast())?;
        if block.copy_data_bytes(0, length, target) != 0 {
            return None;
        }
        encode(&samples)
    }
}

fn encode(samples: &[f32]) -> Option<Vec<u8>> {
    if samples.iter().all(|sample| *sample == 0.0) {
        return None;
    }
    let (left, right) = samples.split_at(samples.len() / 2);
    let convert = |sample: f32| (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
    let mut data = Vec::with_capacity(size_of::<AudioFrame>() * left.len());
    for (left, right) in left.iter().zip(right) {
        data.extend_from_slice(&convert(*left).to_le_bytes());
        data.extend_from_slice(&convert(*right).to_le_bytes());
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaves_channels_and_skips_silence() {
        let data = encode(&[1.0, 0.0, -2.0, 0.5]).unwrap();
        let (samples, _) = data.as_chunks::<2>();
        let samples: Vec<i16> = samples.iter().map(|s| i16::from_le_bytes(*s)).collect();
        assert_eq!(samples, [32767, -32767, 0, 16384]);
        assert_eq!(encode(&[0.0; 4]), None);
    }
}
