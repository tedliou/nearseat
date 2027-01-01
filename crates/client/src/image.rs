//! 在 PNG 與 Windows 剪貼簿使用的點陣圖（DIB）之間轉換，使用系統內建的影像元件。

use anyhow::{Context, Result, ensure};
use windows::{
    Win32::{
        Graphics::{
            Gdi::{BI_BITFIELDS, BITMAPINFOHEADER},
            Imaging::*,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STATFLAG_NONAME, STATSTG,
            STREAM_SEEK_SET,
        },
        UI::Shell::SHCreateMemStream,
    },
    core::GUID,
};

const FILE_HEADER_SIZE: usize = 14;
const INFO_HEADER_SIZE: usize = size_of::<BITMAPINFOHEADER>();

pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    let (header, _) = dib
        .split_first_chunk::<INFO_HEADER_SIZE>()
        .context("點陣圖不完整")?;
    let header: BITMAPINFOHEADER =
        unsafe { header.as_ptr().cast::<BITMAPINFOHEADER>().read_unaligned() };
    // 調色盤與色彩遮罩夾在標頭與像素之間。
    let colors = match (header.biClrUsed, header.biBitCount) {
        (0, bits @ 1..=8) => 1 << bits,
        (used, _) => used as usize,
    };
    let masks =
        if header.biCompression == BI_BITFIELDS.0 && header.biSize as usize == INFO_HEADER_SIZE {
            12
        } else {
            0
        };
    let pixels = FILE_HEADER_SIZE + header.biSize as usize + masks + colors * 4;

    // 補上檔案標頭就是完整的 BMP 檔案。
    let mut file = Vec::with_capacity(FILE_HEADER_SIZE + dib.len());
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&((FILE_HEADER_SIZE + dib.len()) as u32).to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&(pixels as u32).to_le_bytes());
    file.extend_from_slice(dib);

    unsafe {
        let factory = factory()?;
        let frame = decode(&factory, &file)?;
        let output = SHCreateMemStream(None).context("記憶體不足")?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&output, WICBitmapEncoderNoCache)?;
        let mut target = None;
        encoder.CreateNewFrame(&mut target, std::ptr::null_mut())?;
        let target = target.context("無法建立 PNG")?;
        target.Initialize(None)?;
        target.WriteSource(&frame, std::ptr::null())?;
        target.Commit()?;
        encoder.Commit()?;
        read_all(&output)
    }
}

/// 轉成 32 位元的點陣圖。這個格式沒有透明度，透明的部分疊在白色上。
pub fn png_to_dib(png: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let factory = factory()?;
        let frame = decode(&factory, png)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let (mut width, mut height) = (0, 0);
        converter.GetSize(&mut width, &mut height)?;
        let stride = width as usize * 4;
        let mut pixels = vec![0; stride * height as usize];
        converter.CopyPixels(std::ptr::null(), stride as u32, &mut pixels)?;

        let header = BITMAPINFOHEADER {
            biSize: INFO_HEADER_SIZE as u32,
            biWidth: width as i32,
            biHeight: height as i32,
            biPlanes: 1,
            biBitCount: 32,
            biSizeImage: pixels.len() as u32,
            ..Default::default()
        };
        let header: [u8; INFO_HEADER_SIZE] = std::mem::transmute(header);
        let mut dib = Vec::with_capacity(INFO_HEADER_SIZE + pixels.len());
        dib.extend_from_slice(&header);
        // 點陣圖由下往上排列。
        for row in pixels.chunks_exact(stride).rev() {
            let (row, _) = row.as_chunks::<4>();
            for [blue, green, red, alpha] in row {
                let white = 255 - alpha;
                dib.extend([blue + white, green + white, red + white, 255]);
            }
        }
        Ok(dib)
    }
}

unsafe fn factory() -> Result<IWICImagingFactory> {
    let class: *const GUID = &CLSID_WICImagingFactory;
    Ok(unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)? })
}

unsafe fn decode(factory: &IWICImagingFactory, file: &[u8]) -> Result<IWICBitmapFrameDecode> {
    unsafe {
        let stream = SHCreateMemStream(Some(file)).context("記憶體不足")?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .context("無法辨識圖片格式")?;
        Ok(decoder.GetFrame(0)?)
    }
}

unsafe fn read_all(stream: &IStream) -> Result<Vec<u8>> {
    unsafe {
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut data = vec![0; stat.cbSize as usize];
        let mut read = 0;
        stream
            .Read(data.as_mut_ptr().cast(), data.len() as u32, Some(&mut read))
            .ok()?;
        ensure!(read as usize == data.len(), "圖片不完整");
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    use super::*;

    /// 列的順序與色彩通道弄反時，圖片仍然能貼上，只是內容不對。
    #[test]
    fn keeps_orientation_and_colors() {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
        let header = BITMAPINFOHEADER {
            biSize: INFO_HEADER_SIZE as u32,
            biWidth: 1,
            biHeight: 2,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let header: [u8; INFO_HEADER_SIZE] = unsafe { std::mem::transmute(header) };
        // 下方是藍色，上方是紅色。
        let pixels = [[255, 0, 0, 255], [0, 0, 255, 255]];
        let dib = [&header[..], pixels.as_flattened()].concat();

        let restored = png_to_dib(&dib_to_png(&dib).unwrap()).unwrap();
        assert_eq!(restored[INFO_HEADER_SIZE..], *pixels.as_flattened());
    }
}
