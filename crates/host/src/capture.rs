use std::sync::mpsc;

use anyhow::{Context, Result, anyhow};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use nearseat_protocol::{AUDIO_CHANNELS, AUDIO_RATE, now_ns};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send, rc::Retained, runtime::ProtocolObject,
};
use objc2_core_graphics::CGMainDisplayID;
use objc2_core_media::{CMSampleBuffer, kCMTimeZero};
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamOutput, SCStreamOutputType,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    audio,
    encoder::{EncodedFrame, Encoder, InFlight},
};

struct Ivars {
    encoder: Encoder,
    frames: UnboundedSender<Result<EncodedFrame>>,
    sounds: UnboundedSender<Vec<u8>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "NearseatStreamOutput"]
    #[ivars = Ivars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            if kind == SCStreamOutputType::Audio {
                if let Some(sound) = audio::read(sample) {
                    let _ = self.ivars().sounds.send(sound);
                }
                return;
            }
            let captured_ns = now_ns();
            // 畫面沒有變動時也會收到通知，但不含影像。
            if let Some(image) = unsafe { sample.image_buffer() } {
                let time = unsafe { sample.presentation_time_stamp() };
                self.ivars().encoder.encode(&image, time, captured_ns);
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let error = anyhow!("畫面擷取停止：{}", error.localizedDescription());
            let _ = self.ivars().frames.send(Err(error));
        }
    }
);

impl Output {
    fn new(
        encoder: Encoder,
        frames: UnboundedSender<Result<EncodedFrame>>,
        sounds: UnboundedSender<Vec<u8>>,
    ) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars {
            encoder,
            frames,
            sounds,
        });
        unsafe { msg_send![super(this), init] }
    }
}

/// 擷取主螢幕並編碼，捨棄時停止。
pub struct Capture {
    stream: Retained<SCStream>,
    // SCStream 不會持有接收畫面的物件，提早釋放時擷取會中斷。
    _output: Retained<Output>,
    _queues: [DispatchRetained<DispatchQueue>; 2],
}

// SCStream 的方法可以從任何執行緒呼叫。
unsafe impl Send for Capture {}

impl Capture {
    /// 會等待系統回應，不能直接在非同步工作裡呼叫。
    pub fn start(
        bitrate: u32,
        frames: UnboundedSender<Result<EncodedFrame>>,
        sounds: UnboundedSender<Vec<u8>>,
        in_flight: InFlight,
    ) -> Result<Self> {
        unsafe {
            let main = CGMainDisplayID();
            let display = shareable_content()?
                .displays()
                .iter()
                .find(|display| display.displayID() == main)
                .context("找不到可以擷取的螢幕")?;
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            );
            let scale = f64::from(filter.pointPixelScale());
            // H.264 4:2:0 的寬高必須是偶數。
            let pixels = |points: isize| (points as f64 * scale) as usize & !1;
            let (width, height) = (pixels(display.width()), pixels(display.height()));

            let config = SCStreamConfiguration::new();
            config.setWidth(width);
            config.setHeight(height);
            // 0 表示跟隨螢幕更新率。設成剛好 1/120 秒時實測只有約 102 fps。
            config.setMinimumFrameInterval(kCMTimeZero);
            config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            config.setQueueDepth(5);
            // 游標由 Windows 繪製，移動時不必等待影像往返。
            config.setShowsCursor(false);
            config.setCapturesAudio(true);
            config.setSampleRate(AUDIO_RATE as isize);
            config.setChannelCount(isize::from(AUDIO_CHANNELS as i16));

            let encoder = Encoder::new(
                width as i32,
                height as i32,
                bitrate,
                frames.clone(),
                in_flight,
            )?;
            let output = Output::new(encoder, frames, sounds);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            );
            let queue = DispatchQueue::new("nearseat.capture", DispatchQueueAttr::SERIAL);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|error| anyhow!("無法接收畫面：{}", error.localizedDescription()))?;

            // 聲音使用另一個佇列，不會被影像編碼延誤。
            let audio_queue = DispatchQueue::new("nearseat.audio", DispatchQueueAttr::SERIAL);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Audio,
                    Some(&audio_queue),
                )
                .map_err(|error| anyhow!("無法接收聲音：{}", error.localizedDescription()))?;

            let (done, started) = mpsc::channel();
            stream.startCaptureWithCompletionHandler(Some(&RcBlock::new(
                move |error: *mut NSError| {
                    let _ = done.send(check(error));
                },
            )));
            started.recv().context("系統沒有回應擷取要求")??;
            println!("擷取 {width} × {height}，{} Mbps", bitrate / 1_000_000);
            Ok(Self {
                stream,
                _output: output,
                _queues: [queue, audio_queue],
            })
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}

fn shareable_content() -> Result<Retained<SCShareableContent>> {
    let (done, received) = mpsc::channel();
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let content = unsafe { Retained::retain(content) };
            let _ = done.send(check(error).map(|()| content));
        },
    );
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    received
        .recv()
        .context("系統沒有回應螢幕清單要求")?
        .context("請在「系統設定 > 隱私權與安全性 > 螢幕錄製」允許執行 nearseat-host 的程式")?
        .context("系統沒有提供螢幕清單")
}

fn check(error: *mut NSError) -> Result<()> {
    match unsafe { error.as_ref() } {
        Some(error) => Err(anyhow!("{}", error.localizedDescription())),
        None => Ok(()),
    }
}
