use std::{collections::VecDeque, fmt::Write};

use nearseat_protocol::{FrameHeader, Pong};

/// 時鐘會緩慢漂移，只參考最近約 10 秒的量測。
const CLOCK_SAMPLES: usize = 50;

/// 換算 host 與 client 的時鐘。
#[derive(Default)]
pub struct Clock {
    /// （往返時間，host 時鐘減 client 時鐘）
    samples: VecDeque<(u64, i64)>,
}

impl Clock {
    pub fn add(&mut self, pong: Pong, received_ns: u64) {
        let round_trip = received_ns.saturating_sub(pong.client_ns);
        let middle = pong.client_ns + round_trip / 2;
        if self.samples.len() == CLOCK_SAMPLES {
            self.samples.pop_front();
        }
        self.samples
            .push_back((round_trip, pong.host_ns as i64 - middle as i64));
    }

    /// 往返最快的一次受排隊影響最小，誤差不超過它的一半。
    fn best(&self) -> Option<(u64, i64)> {
        self.samples.iter().copied().min_by_key(|sample| sample.0)
    }
}

pub struct Timing {
    pub header: FrameHeader,
    pub bytes: usize,
    pub received_ns: u64,
    /// 顯示卡完成解碼與繪製的時間，之後還要等螢幕更新。
    pub presented_ns: u64,
}

const STAGES: [&str; 5] = ["編碼", "網路", "解碼與繪製", "合計", "畫面間隔"];
const TOTAL: usize = 3;
const INTERVAL: usize = 4;

#[derive(Default)]
pub struct Stats {
    pub clock: Clock,
    stages: [Vec<f64>; STAGES.len()],
    bytes: usize,
    skipped: usize,
    first_ns: u64,
    last_ns: u64,
}

impl Stats {
    pub fn add(&mut self, timing: &Timing) {
        let Some((_, offset)) = self.clock.best() else {
            return;
        };
        let to_client = |host_ns: u64| host_ns as i64 - offset;
        let ms = |from: i64, to: i64| (to - from) as f64 / 1e6;
        let captured = to_client(timing.header.captured_ns);
        let encoded = to_client(timing.header.encoded_ns);
        let received = timing.received_ns as i64;
        let presented = timing.presented_ns as i64;
        let values = [
            ms(captured, encoded),
            ms(encoded, received),
            ms(received, presented),
            ms(captured, presented),
        ];
        for (stage, value) in self.stages.iter_mut().zip(values) {
            stage.push(value);
        }
        if self.last_ns == 0 {
            self.first_ns = timing.presented_ns;
        } else {
            self.stages[INTERVAL].push(ms(self.last_ns as i64, presented));
        }
        self.last_ns = timing.presented_ns;
        self.bytes += timing.bytes;
    }

    /// 記錄一張已解碼但來不及顯示的畫面。
    pub fn skip(&mut self, bytes: usize) {
        self.skipped += 1;
        self.bytes += bytes;
    }

    /// 最近約一秒的合計延遲中位數。
    pub fn recent_total(&self) -> Option<f64> {
        let total = &self.stages[TOTAL];
        percentile(&total[total.len().saturating_sub(120)..], 0.5)
    }

    pub fn summary(&self) -> String {
        let count = self.stages[TOTAL].len();
        let seconds = (self.last_ns - self.first_ns) as f64 / 1e9;
        let Some((round_trip, _)) = self.clock.best().filter(|_| count > 1) else {
            return "沒有收到足夠的畫面，無法統計延遲。".into();
        };
        let mut text = format!(
            "{count} 張畫面，略過 {} 張，{:.1} fps，{:.1} Mbps，時鐘換算誤差 ±{:.2} ms\n\n\
             | 階段 | p50 | p95 | p99 |\n| --- | --- | --- | --- |\n",
            self.skipped,
            (count - 1) as f64 / seconds,
            self.bytes as f64 * 8.0 / seconds / 1e6,
            round_trip as f64 / 2e6,
        );
        for (name, values) in STAGES.iter().zip(&self.stages) {
            let [p50, p95, p99] = [0.5, 0.95, 0.99].map(|q| percentile(values, q).unwrap_or(0.0));
            writeln!(text, "| {name} | {p50:.2} | {p95:.2} | {p99:.2} |").unwrap();
        }
        text
    }
}

fn percentile(values: &[f64], quantile: f64) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let last = sorted.len().checked_sub(1)?;
    Some(sorted[(last as f64 * quantile).round() as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 換算方向弄反時，數字看起來仍然合理，所以用已知的時鐘差驗證。
    #[test]
    fn converts_host_time_with_the_fastest_round_trip() {
        const MS: u64 = 1_000_000;
        let mut stats = Stats::default();
        // host 時鐘比 client 快 1000 ms。第二次往返的去程被延誤，不該採用。
        for (sent, answered, received) in [(10, 1011, 12), (20, 1028, 29)] {
            let pong = Pong {
                client_ns: sent * MS,
                host_ns: answered * MS,
            };
            stats.clock.add(pong, received * MS);
        }
        stats.add(&Timing {
            header: FrameHeader {
                captured_ns: 1100 * MS,
                encoded_ns: 1108 * MS,
            },
            bytes: 0,
            received_ns: 110 * MS,
            presented_ns: 114 * MS,
        });
        let first: Vec<f64> = stats.stages[..=TOTAL].iter().map(|s| s[0]).collect();
        assert_eq!(first, [8.0, 2.0, 4.0, 14.0]);
    }
}
