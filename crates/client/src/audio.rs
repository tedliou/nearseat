//! 播放 Mac 的聲音。

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use nearseat_protocol::{AUDIO_CHANNELS, AUDIO_RATE, AudioFrame};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    Media::Audio::*,
    System::{
        Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree},
        Threading::{CreateEventW, WaitForSingleObject},
    },
};

/// 一次讀寫的裝置緩衝區，單位是 100 奈秒。
const DEVICE_BUFFER: i64 = 200_000;
/// 累積到一定長度才開始播放，用來吸收網路的短暫停頓。網路穩定時使用下限，延遲最低。
const MIN_TARGET: usize = milliseconds(40);
const MAX_TARGET: usize = milliseconds(120);
/// 每次中斷後增加的長度。
const TARGET_INCREASE: usize = milliseconds(20);
/// 存量耗盡後，在這段時間內又收到聲音才算中斷。更久表示 Mac 停止播放，host 沒有送出靜音。
const INTERRUPTION: usize = milliseconds(300);
/// 持續播放這麼久都沒有中斷時，縮短一點。
const STABLE_FRAMES: usize = milliseconds(30_000);
const TARGET_DECREASE: usize = milliseconds(5);
/// 偏離目標超過這個長度時，稍微改變播放速度。
const TOLERANCE: usize = milliseconds(15);
/// 超過這個長度時直接跳到最新的聲音，避免和畫面脫節。
const LIMIT: usize = milliseconds(250);
/// 調整速度的幅度，音高變化小到聽不出來。
const ADJUSTMENT: f64 = 0.003;
const DEVICE_CHECK: Duration = Duration::from_secs(1);

const fn milliseconds(length: usize) -> usize {
    AUDIO_RATE as usize * length / 1000
}

/// 專用執行緒的控制端。
#[derive(Clone)]
pub struct Audio {
    frames: Sender<Vec<AudioFrame>>,
    muted: Arc<AtomicBool>,
}

impl Audio {
    /// 捨棄所有控制端後，執行緒會結束。
    pub fn start() -> (Self, JoinHandle<()>) {
        let (frames, received) = mpsc::channel();
        let muted = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let muted = muted.clone();
            move || run(&received, &muted)
        });
        (Self { frames, muted }, thread)
    }

    pub fn play(&self, frames: Vec<AudioFrame>) {
        let _ = self.frames.send(frames);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn toggle_muted(&self) {
        self.muted.fetch_xor(true, Ordering::Relaxed);
    }
}

fn run(received: &Receiver<Vec<AudioFrame>>, muted: &AtomicBool) {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut buffer = JitterBuffer::default();
    loop {
        // 沒有播放裝置，或裝置被拔除時，過一段時間再嘗試。
        if let Err(error) = play(received, muted, &mut buffer) {
            eprintln!("無法播放聲音：{error:#}");
        } else {
            return;
        }
        let retry = Instant::now() + DEVICE_CHECK;
        while let Some(left) = retry.checked_duration_since(Instant::now()) {
            if let Err(mpsc::RecvTimeoutError::Disconnected) = received.recv_timeout(left) {
                return;
            }
        }
    }
}

/// 使用目前的預設裝置播放。控制端都捨棄時回傳 `Ok`。
fn play(
    received: &Receiver<Vec<AudioFrame>>,
    muted: &AtomicBool,
    buffer: &mut JitterBuffer,
) -> Result<()> {
    let mut device = Device::open()?;
    let mut checked = Instant::now();
    loop {
        loop {
            match received.try_recv() {
                Ok(frames) => buffer.push(&frames),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        device.write(|output| {
            buffer.read(output);
            if muted.load(Ordering::Relaxed) {
                output.fill(AudioFrame::default());
            }
        })?;
        // 使用者更換預設的播放裝置時跟著切換。
        if checked.elapsed() > DEVICE_CHECK {
            checked = Instant::now();
            if default_device()?.1 != device.id {
                device = Device::open()?;
            }
        }
    }
}

struct Device {
    client: IAudioClient,
    render: IAudioRenderClient,
    ready: HANDLE,
    size: u32,
    id: String,
}

impl Device {
    fn open() -> Result<Self> {
        unsafe {
            let (device, id) = default_device()?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let block = AUDIO_CHANNELS * 2;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: AUDIO_CHANNELS,
                nSamplesPerSec: AUDIO_RATE,
                nAvgBytesPerSec: AUDIO_RATE * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // 裝置的取樣率或聲道數不同時，由系統轉換。
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    DEVICE_BUFFER,
                    0,
                    &format,
                    None,
                )
                .context("播放裝置不接受聲音格式")?;
            let ready = CreateEventW(None, false, false, None)?;
            client.SetEventHandle(ready)?;
            let device = Self {
                render: client.GetService()?,
                size: client.GetBufferSize()?,
                client,
                ready,
                id,
            };
            device.client.Start()?;
            Ok(device)
        }
    }

    /// 等裝置需要資料時，以 `fill` 填滿可用的空間。
    fn write(&self, fill: impl FnOnce(&mut [AudioFrame])) -> Result<()> {
        unsafe {
            // 裝置停止回應時也要定期返回，才能處理結束與裝置更換。
            if WaitForSingleObject(self.ready, 200) != WAIT_OBJECT_0 {
                return Ok(());
            }
            let count = self.size - self.client.GetCurrentPadding()?;
            if count == 0 {
                return Ok(());
            }
            let target = self.render.GetBuffer(count)?.cast::<AudioFrame>();
            fill(std::slice::from_raw_parts_mut(target, count as usize));
            self.render.ReleaseBuffer(count, 0)?;
        }
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.ready);
        }
    }
}

fn default_device() -> Result<(IMMDevice, String)> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("沒有播放裝置")?;
        let name = device.GetId()?;
        let id = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok((device, id?))
    }
}

/// 吸收網路抖動，以及兩台電腦取樣時鐘的些微差異。
struct JitterBuffer {
    frames: VecDeque<AudioFrame>,
    /// 目前要維持的存量。
    target: usize,
    /// 存量耗盡後經過的長度。
    starved: Option<usize>,
    /// 上次中斷或調整後連續播放的長度。
    stable: usize,
    playing: bool,
    /// 下一個輸出位置，介於最前面兩個取樣之間。
    position: f64,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self {
            frames: VecDeque::new(),
            target: MIN_TARGET,
            starved: None,
            stable: 0,
            playing: false,
            position: 0.0,
        }
    }
}

impl JitterBuffer {
    fn push(&mut self, frames: &[AudioFrame]) {
        if self
            .starved
            .take()
            .is_some_and(|length| length < INTERRUPTION)
        {
            self.target = (self.target + TARGET_INCREASE).min(MAX_TARGET);
        }
        self.frames.extend(frames);
        if self.frames.len() > LIMIT {
            self.frames.drain(..self.frames.len() - self.target);
        }
    }

    fn read(&mut self, output: &mut [AudioFrame]) {
        // 存量不足時先輸出靜音，累積後再開始，避免斷斷續續。
        self.playing |= self.frames.len() >= self.target;
        let step = match self.frames.len() {
            length if length > self.target + TOLERANCE => 1.0 + ADJUSTMENT,
            length if length + TOLERANCE < self.target => 1.0 - ADJUSTMENT,
            _ => 1.0,
        };
        for frame in output {
            *frame = AudioFrame::default();
            if !self.playing {
                self.starved = self.starved.map(|length| length + 1);
                continue;
            }
            let [Some(first), Some(second)] = [self.frames.front(), self.frames.get(1)] else {
                self.playing = false;
                self.position = 0.0;
                self.stable = 0;
                self.starved = Some(0);
                self.frames.clear();
                continue;
            };
            *frame = std::array::from_fn(|channel| {
                let (a, b) = (f64::from(first[channel]), f64::from(second[channel]));
                (a + (b - a) * self.position).round() as i16
            });
            self.stable += 1;
            if self.stable == STABLE_FRAMES {
                self.stable = 0;
                self.target = (self.target - TARGET_DECREASE).max(MIN_TARGET);
            }
            self.position += step;
            while self.position >= 1.0 {
                self.position -= 1.0;
                self.frames.pop_front();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(length: usize) -> Vec<AudioFrame> {
        (0..length).map(|index| [index as i16, 0]).collect()
    }

    #[test]
    fn waits_for_enough_audio_then_plays_without_changes() {
        let mut buffer = JitterBuffer::default();
        let mut output = vec![[1, 1]; 100];
        buffer.push(&tone(MIN_TARGET - 1));
        buffer.read(&mut output);
        assert_eq!(output, vec![[0, 0]; 100]);

        buffer.push(&[[0, 0]]);
        buffer.read(&mut output);
        assert_eq!(output, tone(100));
    }

    /// 兩台電腦的時鐘差會持續累積，存量要能自己回到目標附近。
    #[test]
    fn keeps_latency_bounded_when_the_clocks_differ() {
        let mut buffer = JitterBuffer::default();
        let mut output = vec![[0, 0]; 480];
        // 來源每秒多送 0.1%，持續約 2 分鐘。
        for tick in 0..12_000 {
            buffer.push(&tone(if tick % 2 == 0 { 481 } else { 480 }));
            buffer.read(&mut output);
            assert!(buffer.frames.len() <= MIN_TARGET + TOLERANCE + 960);
        }
        assert!(buffer.playing);
    }

    /// 播放一段聲音後停止指定的長度。
    fn play_then_wait(buffer: &mut JitterBuffer, wait: usize) {
        let mut output = vec![[0, 0]; 480];
        buffer.push(&tone(MAX_TARGET));
        for _ in 0..(MAX_TARGET + wait) / output.len() + 1 {
            buffer.read(&mut output);
        }
    }

    #[test]
    fn grows_only_after_short_interruptions_and_recovers_when_stable() {
        let mut buffer = JitterBuffer::default();
        for _ in 0..10 {
            play_then_wait(&mut buffer, INTERRUPTION);
        }
        assert_eq!(buffer.target, MIN_TARGET);

        for _ in 0..10 {
            play_then_wait(&mut buffer, milliseconds(50));
        }
        assert_eq!(buffer.target, MAX_TARGET);

        let mut output = vec![[0, 0]; 480];
        buffer.push(&tone(MAX_TARGET));
        for _ in 0..STABLE_FRAMES / output.len() + 2 {
            buffer.push(&tone(output.len()));
            buffer.read(&mut output);
        }
        assert_eq!(buffer.target, MAX_TARGET - TARGET_DECREASE);
    }
}
