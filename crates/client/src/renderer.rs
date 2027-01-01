use std::mem::ManuallyDrop;

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::Threading::{CreateEventW, INFINITE, WaitForSingleObject},
    },
    core::Interface,
};

use crate::decoder::Picture;

const FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

type Size = (u32, u32);

/// 把解碼後的畫面等比例縮放到視窗，由顯示卡的影像處理器轉換色彩。
pub struct Renderer {
    device: ID3D11Device,
    context: ID3D11VideoContext1,
    video: ID3D11VideoDevice,
    swap_chain: IDXGISwapChain1,
    window: Size,
    processor: Option<Processor>,
    finished: Finished,
}

struct Processor {
    input: Size,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    target: ID3D11VideoProcessorOutputView,
}

impl Renderer {
    pub fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("無法使用顯示卡的影像功能")?;
            let (device, context) = (device.unwrap(), context.unwrap());
            // 解碼器會在自己的執行緒使用同一個裝置。
            let _ = context
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);

            let dxgi: IDXGIDevice1 = device.cast()?;
            dxgi.SetMaximumFrameLatency(1)?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let swap_chain = factory.CreateSwapChainForHwnd(
                &device,
                hwnd,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Format: FORMAT,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    ..Default::default()
                },
                None,
                None,
            )?;
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
            let desc = swap_chain.GetDesc1()?;
            Ok(Self {
                finished: Finished::new(&device, context.cast()?)?,
                context: context.cast()?,
                video: device.cast()?,
                device,
                swap_chain,
                window: (desc.Width, desc.Height),
                processor: None,
            })
        }
    }

    /// 畫面在視窗裡的位置，還沒有畫面時是 `None`。
    pub fn picture_area(&self) -> Option<RECT> {
        let processor = self.processor.as_ref()?;
        Some(fit(processor.input, self.window))
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn resize(&mut self, window: Size) -> Result<()> {
        // 最小化時大小是 0，沿用原本的緩衝區。
        if window == self.window || window.0 == 0 || window.1 == 0 {
            return Ok(());
        }
        // 調整大小前要先釋放所有指向緩衝區的物件。
        self.processor = None;
        self.window = window;
        unsafe {
            self.swap_chain.ResizeBuffers(
                0,
                window.0,
                window.1,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
        }
        Ok(())
    }

    /// 繪製並送出畫面，等顯示卡完成解碼與繪製後才返回。
    pub fn draw(&mut self, picture: &Picture) -> Result<()> {
        let area = picture.area;
        let input = (
            (area.right - area.left) as u32,
            (area.bottom - area.top) as u32,
        );
        if self.processor.as_ref().is_none_or(|p| p.input != input) {
            self.processor = Some(unsafe { self.create_processor(input)? });
        }
        let Processor {
            enumerator,
            processor,
            target,
            ..
        } = self.processor.as_ref().unwrap();
        unsafe {
            let mut desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            desc.Anonymous.Texture2D.ArraySlice = picture.index;
            let mut source = None;
            self.video.CreateVideoProcessorInputView(
                &picture.texture,
                enumerator,
                &desc,
                Some(&mut source),
            )?;
            self.context
                .VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&area));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(source),
                ..Default::default()
            };
            let result =
                self.context
                    .VideoProcessorBlt(processor, target, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
            // 間隔 0 不等待垂直同步，由系統在下次更新時取最新的一張，不會撕裂。
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        self.finished.wait()
    }

    unsafe fn create_processor(&self, input: Size) -> Result<Processor> {
        unsafe {
            let enumerator =
                self.video
                    .CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                        InputWidth: input.0,
                        InputHeight: input.1,
                        OutputWidth: self.window.0,
                        OutputHeight: self.window.1,
                        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                        ..Default::default()
                    })?;
            let processor = self.video.CreateVideoProcessor(&enumerator, 0)?;
            self.context.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            self.context.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            // 關閉驅動程式的降噪與銳化，避免更動文字邊緣。
            self.context
                .VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            self.context.VideoProcessorSetStreamDestRect(
                &processor,
                0,
                true,
                Some(&fit(input, self.window)),
            );
            let back: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut target = None;
            self.video.CreateVideoProcessorOutputView(
                &back,
                &enumerator,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut target),
            )?;
            Ok(Processor {
                input,
                enumerator,
                processor,
                target: target.context("無法建立輸出畫面")?,
            })
        }
    }
}

/// 等待顯示卡執行完先前送出的指令。
struct Finished {
    context: ID3D11DeviceContext4,
    fence: ID3D11Fence,
    event: HANDLE,
    value: u64,
}

impl Finished {
    fn new(device: &ID3D11Device, context: ID3D11DeviceContext4) -> Result<Self> {
        unsafe {
            let mut fence = None;
            device
                .cast::<ID3D11Device5>()?
                .CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence)?;
            Ok(Self {
                context,
                fence: fence.context("無法建立顯示卡同步物件")?,
                event: CreateEventW(None, false, false, None)?,
                value: 0,
            })
        }
    }

    fn wait(&mut self) -> Result<()> {
        self.value += 1;
        unsafe {
            self.context.Signal(&self.fence, self.value)?;
            self.context.Flush();
            self.fence.SetEventOnCompletion(self.value, self.event)?;
            WaitForSingleObject(self.event, INFINITE);
        }
        Ok(())
    }
}

impl Drop for Finished {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.event) };
    }
}

/// 維持比例置中，其餘留黑。
fn fit(input: Size, window: Size) -> RECT {
    let scale = f64::min(
        f64::from(window.0) / f64::from(input.0),
        f64::from(window.1) / f64::from(input.1),
    );
    let side = |input: u32, window: u32| {
        let length = (f64::from(input) * scale).round() as i32;
        let start = (window as i32 - length) / 2;
        (start, start + length)
    };
    let (left, right) = side(input.0, window.0);
    let (top, bottom) = side(input.1, window.1);
    RECT {
        left,
        top,
        right,
        bottom,
    }
}
