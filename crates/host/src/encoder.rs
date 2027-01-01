use std::{
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Result, ensure};
use nearseat_protocol::{FrameHeader, now_ns};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, kCFBooleanFalse,
    kCFBooleanTrue,
};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_H264,
};
use objc2_core_video::CVImageBuffer;
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTProfileLevel_H264_High_AutoLevel, kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::annexb;

/// 已開始編碼但對方還沒確認收到的畫面數上限，120 Hz 時約 50 ms。
const MAX_IN_FLIGHT: usize = 6;

#[derive(Clone, Default)]
pub struct InFlight(Arc<AtomicUsize>);

impl InFlight {
    fn try_enter(&self) -> bool {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_IN_FLIGHT).then_some(count + 1)
            })
            .is_ok()
    }

    pub fn leave(&self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct EncodedFrame {
    pub header: FrameHeader,
    pub data: Vec<u8>,
}

struct Output {
    frames: UnboundedSender<Result<EncodedFrame>>,
    in_flight: InFlight,
}

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    // VideoToolbox 的回呼會讀取這個位址，所以要活得比 session 久。
    output: Box<Output>,
}

// VTCompressionSession 可以從任何執行緒呼叫，其餘欄位本身就是 Send + Sync。
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

impl Encoder {
    pub fn new(
        width: i32,
        height: i32,
        bitrate: u32,
        frames: UnboundedSender<Result<EncodedFrame>>,
        in_flight: InFlight,
    ) -> Result<Self> {
        let output = Box::new(Output { frames, in_flight });
        let mut session = ptr::null_mut();
        let session = unsafe {
            let yes: &CFBoolean = kCFBooleanTrue.unwrap();
            let specification = CFDictionary::<CFString, CFBoolean>::from_slices(
                &[
                    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
                    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
                ],
                &[yes, yes],
            );
            let status = VTCompressionSession::create(
                None,
                width,
                height,
                kCMVideoCodecType_H264,
                Some(specification.as_opaque()),
                None,
                None,
                Some(on_encoded),
                ptr::from_ref(&*output).cast_mut().cast(),
                NonNull::from(&mut session),
            );
            ensure!(status == 0, "無法建立 H.264 硬體編碼器（{status}）");
            CFRetained::from_raw(NonNull::new(session).unwrap())
        };
        let encoder = Self { session, output };
        unsafe {
            let yes: &CFType = kCFBooleanTrue.unwrap();
            let no: &CFType = kCFBooleanFalse.unwrap();
            encoder.set(kVTCompressionPropertyKey_RealTime, yes)?;
            encoder.set(kVTCompressionPropertyKey_AllowFrameReordering, no)?;
            encoder.set(
                kVTCompressionPropertyKey_ProfileLevel,
                kVTProfileLevel_H264_High_AutoLevel,
            )?;
            encoder.set(
                kVTCompressionPropertyKey_AverageBitRate,
                &CFNumber::new_i32(bitrate as i32),
            )?;
            encoder.set(
                kVTCompressionPropertyKey_ExpectedFrameRate,
                &CFNumber::new_i32(120),
            )?;
            // QUIC 會重傳遺失的資料，所以只有第一張需要是關鍵畫面。
            encoder.set(
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                &CFNumber::new_i32(i32::MAX),
            )?;
        }
        Ok(encoder)
    }

    unsafe fn set(&self, key: &CFString, value: &CFType) -> Result<()> {
        let status = unsafe { VTSessionSetProperty(&self.session, key, Some(value)) };
        ensure!(status == 0, "編碼器不接受 {key}（{status}）");
        Ok(())
    }

    /// 送出一張畫面。還沒送達的畫面太多時直接略過。
    pub fn encode(&self, image: &CVImageBuffer, time: CMTime, captured_ns: u64) {
        if !self.output.in_flight.try_enter() {
            return;
        }
        let status = unsafe {
            self.session.encode_frame(
                image,
                time,
                kCMTimeInvalid,
                None,
                // 回呼會原樣收到這個值，用來帶入擷取時間，不會當成指標讀取。
                ptr::without_provenance_mut(captured_ns as usize),
                ptr::null_mut(),
            )
        };
        if status != 0 {
            self.output.in_flight.leave();
            eprintln!("編碼失敗（{status}）");
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // 等待進行中的回呼結束，之後才能釋放 output。
        unsafe {
            self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
        }
    }
}

unsafe extern "C-unwind" fn on_encoded(
    output: *mut c_void,
    captured_ns: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    let encoded_ns = now_ns();
    let output = unsafe { &*output.cast::<Output>() };
    let data = match unsafe { sample.as_ref() } {
        Some(sample) if status == 0 => unsafe { to_annexb(sample) },
        _ => None,
    };
    let sent = data.is_some_and(|data| {
        let header = FrameHeader {
            captured_ns: captured_ns.addr() as u64,
            encoded_ns,
        };
        output
            .frames
            .send(Ok(EncodedFrame { header, data }))
            .is_ok()
    });
    if !sent {
        output.in_flight.leave();
    }
}

unsafe fn to_annexb(sample: &CMSampleBuffer) -> Option<Vec<u8>> {
    unsafe {
        let mut data = Vec::new();
        if is_key_frame(sample) {
            let format = sample.format_description()?;
            append_parameter_sets(&format, &mut data)?;
        }
        let block = sample.data_buffer()?;
        let start = data.len();
        let length = block.data_length();
        data.resize(start + length, 0);
        let status =
            block.copy_data_bytes(0, length, NonNull::new(data[start..].as_mut_ptr().cast())?);
        (status == 0 && annexb::replace_lengths(&mut data[start..])).then_some(data)
    }
}

unsafe fn is_key_frame(sample: &CMSampleBuffer) -> bool {
    unsafe {
        let Some(attachments) = sample.sample_attachments_array(false) else {
            return true;
        };
        if attachments.is_empty() {
            return true;
        }
        let first = &*attachments.value_at_index(0).cast::<CFDictionary>();
        !first.contains_ptr_key(ptr::from_ref(kCMSampleAttachmentKey_NotSync).cast())
    }
}

unsafe fn append_parameter_sets(format: &CMFormatDescription, data: &mut Vec<u8>) -> Option<()> {
    let mut count = 1;
    let mut index = 0;
    while index < count {
        let (mut set, mut size) = (ptr::null(), 0);
        let status = unsafe {
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                format,
                index,
                &mut set,
                &mut size,
                &mut count,
                ptr::null_mut(),
            )
        };
        if status != 0 {
            return None;
        }
        data.extend_from_slice(&annexb::START_CODE);
        data.extend_from_slice(unsafe { std::slice::from_raw_parts(set, size) });
        index += 1;
    }
    Some(())
}
