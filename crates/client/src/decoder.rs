use std::mem::ManuallyDrop;

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D},
        Media::MediaFoundation::*,
        System::Com::CoTaskMemFree,
    },
    core::Interface,
};

/// 解碼後的畫面，留在顯示卡記憶體。
pub struct Picture {
    pub texture: ID3D11Texture2D,
    pub index: u32,
    /// 有效範圍。1080p 的編碼高度是 1088，多出的部分要裁掉。
    pub area: RECT,
    // 材質屬於解碼器的重複使用池，持有 sample 才不會被下一張畫面覆寫。
    _sample: IMFSample,
}

/// Windows 內建的 H.264 解碼器，透過 Direct3D 11 使用顯示卡解碼。
pub struct Decoder {
    transform: IMFTransform,
    area: RECT,
}

impl Decoder {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
            let transform = find_decoder()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)?;

            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("無法建立 Direct3D 裝置管理員")?;
            manager.ResetDevice(device, token)?;
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("顯示卡不支援 H.264 硬體解碼")?;

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            transform.SetInputType(0, &input, 0)?;

            let mut decoder = Self {
                transform,
                area: RECT::default(),
            };
            decoder.select_output()?;
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            Ok(decoder)
        }
    }

    /// 送入一張畫面並取出解碼結果。
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Picture>> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut target = std::ptr::null_mut();
            buffer.Lock(&mut target, None, None)?;
            target.copy_from_nonoverlapping(data.as_ptr(), data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            self.transform.ProcessInput(0, &sample, 0)?;

            let mut latest = None;
            while let Some(picture) = self.next_output()? {
                latest = Some(picture);
            }
            Ok(latest)
        }
    }

    unsafe fn next_output(&mut self) -> Result<Option<Picture>> {
        unsafe {
            loop {
                let mut output = [MFT_OUTPUT_DATA_BUFFER::default()];
                let mut status = 0;
                let result = self.transform.ProcessOutput(0, &mut output, &mut status);
                let [output] = output;
                let sample = ManuallyDrop::into_inner(output.pSample);
                drop(ManuallyDrop::into_inner(output.pEvents));
                match result {
                    Ok(()) => {}
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(None);
                    }
                    Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.select_output()?;
                        continue;
                    }
                    Err(error) => return Err(error).context("解碼失敗"),
                }
                let sample = sample.context("解碼器沒有提供畫面")?;
                let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
                let mut texture: Option<ID3D11Texture2D> = None;
                buffer.GetResource(&ID3D11Texture2D::IID, (&raw mut texture).cast())?;
                return Ok(Some(Picture {
                    texture: texture.context("解碼器沒有提供材質")?,
                    index: buffer.GetSubresourceIndex()?,
                    area: self.area,
                    _sample: sample,
                }));
            }
        }
    }

    unsafe fn select_output(&mut self) -> Result<()> {
        unsafe {
            for index in 0.. {
                let output = self
                    .transform
                    .GetOutputAvailableType(0, index)
                    .context("解碼器不支援 NV12 輸出")?;
                if output.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    self.transform.SetOutputType(0, &output, 0)?;
                    self.area = visible_area(&output)?;
                    break;
                }
            }
            Ok(())
        }
    }
}

unsafe fn find_decoder() -> Result<IMFTransform> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut list = std::ptr::null_mut();
        let mut count = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut count,
        )?;
        // 逐一取出才會釋放每個 COM 物件。
        let found: Vec<Option<IMFActivate>> =
            (0..count as usize).map(|i| list.add(i).read()).collect();
        CoTaskMemFree(Some(list.cast()));
        let first = found.into_iter().flatten().next();
        let activate = first.context("這台電腦沒有 H.264 解碼器")?;
        Ok(activate.ActivateObject()?)
    }
}

unsafe fn visible_area(output: &IMFMediaType) -> Result<RECT> {
    unsafe {
        let mut bytes = [0; size_of::<MFVideoArea>()];
        if output
            .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut bytes, None)
            .is_ok()
        {
            let area: MFVideoArea = bytes.as_ptr().cast::<MFVideoArea>().read_unaligned();
            let (left, top) = (area.OffsetX.value.into(), area.OffsetY.value.into());
            return Ok(RECT {
                left,
                top,
                right: left + area.Area.cx,
                bottom: top + area.Area.cy,
            });
        }
        let size = output.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        Ok(RECT {
            left: 0,
            top: 0,
            right: (size >> 32) as i32,
            bottom: size as u32 as i32,
        })
    }
}
