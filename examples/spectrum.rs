//! IFスペクトラム・ウォーターフォール表示（別ウィンドウ）
//!   cargo run --example spectrum            # /tmp/ifout で待ち受け
//!   cargo run --example spectrum -- --demo  # 模擬信号
//! 起動後、thsdrで `IFOUT ifout` を実行する（端末UIでは w キー）。
//! 横軸は設定周波数から計算した受信周波数で表示する。設定周波数は端末UIが
//! /tmp/thsdr_freq に送る（または --freq で指定）。IFは反転なしで、
//! 受信周波数 = 設定周波数 + (IF周波数 - IF中心)。IF中心は --if-center（既定12000 Hz）。
//! Raspberry Pi向けに、描画頻度（--fps）と全画面表示（--fullscreen）を指定できる。
//! 窓関数と回転因子は起動時に一度だけ計算し、テクスチャは新しいデータがあるときだけ更新する。
use eframe::egui;
use interprocess::local_socket::LocalSocketListener;
use std::{
    f32::consts::PI,
    io::Read,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

const N: usize = 1024; // thsdrのCHUNK_SIZEと同じ
const FS: f32 = 48_000.0; // thsdrのSAMPLING_FREQと同じ
const BINS: usize = N / 2;
const HISTORY: usize = 300; // ウォーターフォールの行数
/// 端末UIから設定周波数（Hz、10進1行）を受け取る名前付きパイプ
const FREQ_SOCKET: &str = "/tmp/thsdr_freq";

enum Msg {
    Samples(Vec<f32>),
    Tuned(u64),
    Error(String),
}

/// 受信周波数で目盛りを付ける間隔（Hz）
const TICK_HZ: i64 = 5_000;

/// IF周波数(Hz)を受信周波数(Hz)に変換する
fn rf_hz(tuned: u64, if_center: f64, if_hz: f64) -> f64 {
    tuned as f64 + (if_hz - if_center)
}

/// 0..FS/2 の範囲に入る、TICK_HZ の倍数の受信周波数（Hz）
fn rf_ticks(tuned: u64, if_center: f64) -> Vec<i64> {
    let lo = rf_hz(tuned, if_center, 0.0);
    let hi = rf_hz(tuned, if_center, FS as f64 / 2.0);
    let mut t = (lo / TICK_HZ as f64).ceil() as i64 * TICK_HZ;
    let mut ticks = Vec::new();
    while (t as f64) <= hi {
        ticks.push(t);
        t += TICK_HZ;
    }
    ticks
}

/// 1024点FFTの窓関数と回転因子（起動時に1回だけ計算）
struct Fft {
    window: Vec<f32>,
    twiddle: Vec<(f32, f32)>, // exp(-j2πk/N), k = 0..N/2
}

impl Fft {
    fn new() -> Self {
        Self {
            window: (0..N).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / N as f32).cos()).collect(),
            twiddle: (0..N / 2)
                .map(|k| {
                    let a = -2.0 * PI * k as f32 / N as f32;
                    (a.cos(), a.sin())
                })
                .collect(),
        }
    }

    /// 基数2のFFT（in-place）
    fn transform(&self, re: &mut [f32], im: &mut [f32]) {
        let n = re.len();
        let mut j = 0;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let stride = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (wr, wi) = self.twiddle[k * stride];
                    let (a, b) = (start + k, start + k + len / 2);
                    let tr = re[b] * wr - im[b] * wi;
                    let ti = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            len <<= 1;
        }
    }

    /// ハン窓をかけたパワースペクトル（dB、0..FS/2）
    fn spectrum_db(&self, samples: &[f32]) -> Vec<f32> {
        let mut re: Vec<f32> = samples.iter().zip(&self.window).map(|(x, w)| x * w).collect();
        let mut im = vec![0.0; N];
        self.transform(&mut re, &mut im);
        (0..BINS)
            .map(|k| {
                let p = (re[k] * re[k] + im[k] * im[k]) / (N as f32 * N as f32);
                10.0 * (p + 1e-20).log10()
            })
            .collect()
    }
}

fn listen_freq(tx: Sender<Msg>) {
    #[cfg(unix)]
    let _ = std::fs::remove_file(FREQ_SOCKET);
    let listener = match LocalSocketListener::bind(FREQ_SOCKET) {
        Ok(l) => l,
        Err(e) => {
            let _ = tx.send(Msg::Error(format!("{}: {}", FREQ_SOCKET, e)));
            return;
        }
    };
    for conn in listener.incoming() {
        let Ok(mut conn) = conn else { continue };
        let mut text = String::new();
        if conn.read_to_string(&mut text).is_err() {
            continue;
        }
        for hz in text.lines().filter_map(|l| l.trim().parse().ok()) {
            if tx.send(Msg::Tuned(hz)).is_err() {
                return;
            }
        }
    }
}

fn listen(name: String, tx: Sender<Msg>) {
    #[cfg(unix)]
    let _ = std::fs::remove_file(&name);
    let listener = match LocalSocketListener::bind(name.as_str()) {
        Ok(l) => l,
        Err(e) => {
            let _ = tx.send(Msg::Error(format!("{}: {}", name, e)));
            return;
        }
    };
    // thsdrは1チャンク（1024個のf32）ごとに接続して書き込む
    for conn in listener.incoming() {
        let Ok(mut conn) = conn else { continue };
        let mut bytes = Vec::with_capacity(N * 4);
        if conn.read_to_end(&mut bytes).is_err() || bytes.len() < N * 4 {
            continue;
        }
        let samples = bytes[..N * 4]
            .chunks_exact(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        if tx.send(Msg::Samples(samples)).is_err() {
            break;
        }
    }
}

fn demo(tx: Sender<Msg>) {
    let mut t = 0usize;
    let mut noise = 12345u32;
    loop {
        // 時刻はf64で扱い、長時間動かしても位相精度が落ちないようにする
        let sweep = 6_000.0 + 4_000.0 * ((t as f64 / FS as f64) * 0.2).sin();
        let samples = (0..N)
            .map(|i| {
                let s = (t + i) as f64 / FS as f64;
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let tone = (2.0 * std::f64::consts::PI * (12_000.0 * s).fract()).sin();
                let swept = (2.0 * std::f64::consts::PI * (sweep * s).fract()).sin();
                (0.3 * tone + 0.05 * swept) as f32 + 0.002 * (noise as f32 / u32::MAX as f32 - 0.5)
            })
            .collect();
        t += N;
        if tx.send(Msg::Samples(samples)).is_err() {
            break;
        }
        thread::sleep(Duration::from_secs_f32(N as f32 / FS));
    }
}

fn colormap(v: f32) -> egui::Color32 {
    // 0..1 を 黒→青→シアン→黄→赤 に対応させる
    let stops = [(0, 0, 0), (0, 0, 160), (0, 200, 220), (255, 230, 0), (255, 40, 0)];
    let x = v.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let i = (x as usize).min(stops.len() - 2);
    let f = x - i as f32;
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * f) as u8;
    let (a, b) = (stops[i], stops[i + 1]);
    egui::Color32::from_rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

struct App {
    fft: Fft,
    frame_interval: Duration,
    rx: Receiver<Msg>,
    source: String,
    tuned: Option<u64>,
    if_center: f64,
    status: String,
    latest: Vec<f32>,
    average: Vec<f32>,
    waterfall: Vec<egui::Color32>, // HISTORY行 × BINS列、先頭が最新
    texture: Option<egui::TextureHandle>,
    last_data: Option<Instant>,
    peak: f32, // 直近チャンクの入力ピーク値（無音の判別用）
    floor: f32,
    range: f32,
    smoothing: f32,
}

impl App {
    fn new(rx: Receiver<Msg>, source: String, fps: u32, tuned: Option<u64>, if_center: f64) -> Self {
        Self {
            fft: Fft::new(),
            frame_interval: Duration::from_secs_f32(1.0 / fps as f32),
            rx,
            source,
            tuned,
            if_center,
            status: "waiting for IF data".into(),
            latest: vec![-120.0; BINS],
            average: vec![-120.0; BINS],
            waterfall: vec![egui::Color32::BLACK; HISTORY * BINS],
            texture: None,
            last_data: None,
            peak: 0.0,
            floor: -110.0,
            range: 80.0,
            smoothing: 0.5,
        }
    }
    fn push(&mut self, samples: &[f32]) {
        self.peak = samples.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        self.latest = self.fft.spectrum_db(samples);
        for (a, &v) in self.average.iter_mut().zip(&self.latest) {
            *a = self.smoothing * *a + (1.0 - self.smoothing) * v;
        }
        self.waterfall.rotate_right(BINS);
        for (px, &v) in self.waterfall[..BINS].iter_mut().zip(&self.latest) {
            *px = colormap((v - self.floor) / self.range);
        }
        self.last_data = Some(Instant::now());
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut changed = false;
        while let Ok(item) = self.rx.try_recv() {
            match item {
                Msg::Samples(samples) => {
                    self.push(&samples);
                    changed = true;
                }
                Msg::Tuned(hz) => {
                    if self.tuned != Some(hz) {
                        // 周波数が変わったら、古い履歴は別の周波数なので消す
                        self.tuned = Some(hz);
                        self.waterfall.fill(egui::Color32::BLACK);
                        changed = true;
                    }
                }
                Msg::Error(e) => self.status = e,
            }
        }
        if changed && self.last_data.is_some() {
            self.status = if self.peak == 0.0 {
                "receiving, but input is silent (all zero)".into()
            } else {
                format!("receiving, peak {:.1} dBFS", 20.0 * self.peak.log10())
            };
        } else if matches!(self.last_data, Some(t) if t.elapsed() > Duration::from_secs(2)) {
            self.status = "stale (no IF data for 2 s)".into();
        }

        egui::TopBottomPanel::top("controls").show(ctx, |ui| {
            // 小型画面では折り返して配置する
            ui.spacing_mut().slider_width = 70.0;
            ui.horizontal_wrapped(|ui| {
                let tuned = self
                    .tuned
                    .map(|hz| format!("{:.6} MHz", hz as f64 / 1e6))
                    .unwrap_or_else(|| "freq unknown (IF axis)".into());
                ui.label(format!("{}  |  {}  |  {}", tuned, self.source, self.status));
                ui.separator();
                ui.add(egui::Slider::new(&mut self.floor, -160.0..=-20.0).text("floor"));
                ui.add(egui::Slider::new(&mut self.range, 20.0..=140.0).text("range"));
                ui.add(egui::Slider::new(&mut self.smoothing, 0.0..=0.95).text("avg"));
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            let full = ui.available_rect_before_wrap();
            let axis_h = 18.0;
            let split = full.top() + (full.height() - axis_h) * 0.4;
            let spec = egui::Rect::from_min_max(full.min, egui::pos2(full.right(), split));
            let axis = egui::Rect::from_min_max(
                egui::pos2(full.left(), split),
                egui::pos2(full.right(), split + axis_h),
            );
            let wf = egui::Rect::from_min_max(egui::pos2(full.left(), split + axis_h), full.max);
            let painter = ui.painter_at(full);
            let grid = egui::Stroke::new(1.0, egui::Color32::from_gray(50));
            painter.rect_filled(spec, 0.0, egui::Color32::from_gray(15));

            // 周波数目盛り：設定周波数がわかれば受信周波数、なければIF周波数
            let x_of = |if_hz: f64| spec.left() + spec.width() * (if_hz / (FS as f64 / 2.0)) as f32;
            let ticks: Vec<(f64, String)> = match self.tuned {
                Some(tuned) => rf_ticks(tuned, self.if_center)
                    .into_iter()
                    .map(|rf| (rf as f64 - tuned as f64 + self.if_center, format!("{:.3}", rf as f64 / 1e6)))
                    .collect(),
                None => (0..=24).step_by(4).map(|k| (k as f64 * 1e3, format!("{} kHz", k))).collect(),
            };
            for (if_hz, label) in ticks {
                let x = x_of(if_hz);
                painter.line_segment([egui::pos2(x, spec.top()), egui::pos2(x, spec.bottom())], grid);
                painter.text(
                    egui::pos2(x.clamp(axis.left() + 24.0, axis.right() - 24.0), axis.center().y),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::proportional(11.0),
                    egui::Color32::LIGHT_GRAY,
                );
            }
            if self.tuned.is_some() {
                // 設定周波数（IF中心）の位置
                let x = x_of(self.if_center);
                let marker = egui::Stroke::new(1.0, egui::Color32::from_rgb(255, 120, 120));
                painter.line_segment([egui::pos2(x, spec.top()), egui::pos2(x, spec.bottom())], marker);
                painter.text(
                    egui::pos2(axis.right() - 2.0, axis.center().y),
                    egui::Align2::RIGHT_CENTER,
                    "MHz",
                    egui::FontId::proportional(11.0),
                    egui::Color32::GRAY,
                );
            }
            // レベル目盛り（20 dBごと）
            let to_y = |db: f32| spec.bottom() - spec.height() * ((db - self.floor) / self.range).clamp(0.0, 1.0);
            let mut db = (self.floor / 20.0).ceil() * 20.0;
            while db <= self.floor + self.range {
                let y = to_y(db);
                painter.line_segment([egui::pos2(spec.left(), y), egui::pos2(spec.right(), y)], grid);
                painter.text(
                    egui::pos2(spec.left() + 4.0, y),
                    egui::Align2::LEFT_BOTTOM,
                    format!("{} dB", db),
                    egui::FontId::proportional(11.0),
                    egui::Color32::GRAY,
                );
                db += 20.0;
            }
            let points: Vec<egui::Pos2> = self
                .average
                .iter()
                .enumerate()
                .map(|(k, &v)| egui::pos2(spec.left() + spec.width() * k as f32 / (BINS - 1) as f32, to_y(v)))
                .collect();
            painter.add(egui::Shape::line(points, egui::Stroke::new(1.5, egui::Color32::from_rgb(90, 220, 120))));

            // ウォーターフォール
            let image = egui::ColorImage {
                size: [BINS, HISTORY],
                pixels: self.waterfall.clone(),
                source_size: egui::vec2(BINS as f32, HISTORY as f32),
            };
            let texture = self.texture.get_or_insert_with(|| {
                ctx.load_texture("waterfall", image.clone(), egui::TextureOptions::LINEAR)
            });
            if changed {
                texture.set(image, egui::TextureOptions::LINEAR);
            }
            painter.image(
                texture.id(),
                wf,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        });
        ctx.request_repaint_after(self.frame_interval);
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help") {
        println!("Usage: cargo run --example spectrum -- [--demo] [--fps N] [--fullscreen] [--freq MHz] [--if-center Hz] [NAME]\n  --freq MHz: tuned frequency until radio_ui sends one via /tmp/thsdr_freq.\n  --if-center Hz: IF frequency of the tuned frequency (default 12000; e.g. 12020).\n  NAME: IF output pipe name (default ifout -> /tmp/ifout).\n  --fps N: redraw rate, 1-60 (default 25; try 10-15 on Raspberry Pi 3).\n  --fullscreen: fill the screen (small Pi displays).\n  Then run `IFOUT NAME` in thsdr (key w in radio_ui sends IFOUT ifout).");
        return Ok(());
    }
    let demo_mode = args.iter().any(|a| a == "--demo");
    let fullscreen = args.iter().any(|a| a == "--fullscreen");
    let mut fps = 25u32;
    let mut tuned = None;
    let mut if_center = 12_000.0f64;
    let fail = |m: &str| -> ! {
        eprintln!("{}", m);
        std::process::exit(2)
    };
    let mut name = "ifout".to_string();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--demo" | "--fullscreen" => (),
            "--fps" => match it.next().and_then(|v| v.parse().ok()).filter(|v| (1..=60).contains(v)) {
                Some(v) => fps = v,
                None => fail("--fps needs a number from 1 to 60"),
            },
            "--freq" => match it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0 && *v < 1e4) {
                Some(mhz) => tuned = Some((mhz * 1e6).round() as u64),
                None => fail("--freq needs MHz, e.g. 145.0"),
            },
            "--if-center" => match it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0 && *v < FS as f64 / 2.0) {
                Some(hz) => if_center = hz,
                None => fail("--if-center needs Hz between 0 and 24000"),
            },
            a if a.starts_with("--") => fail(&format!("Unknown option: {}", a)),
            a => name = a.to_string(),
        }
    }
    let (tx, rx) = mpsc::channel();
    {
        let tx = tx.clone();
        thread::spawn(move || listen_freq(tx));
    }
    let source = if demo_mode {
        thread::spawn(move || demo(tx));
        "DEMO (simulated IF)".to_string()
    } else {
        let path = format!("/tmp/{}", name);
        let p = path.clone();
        thread::spawn(move || listen(p, tx));
        path
    };
    eframe::run_native(
        "THSDR IF spectrum / waterfall",
        eframe::NativeOptions {
            // 800×480（Pi用7インチ画面）に収まる初期サイズ
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([800.0, 460.0])
                .with_min_inner_size([320.0, 240.0])
                .with_fullscreen(fullscreen),
            ..Default::default()
        },
        Box::new(move |_cc| Ok(Box::new(App::new(rx, source, fps, tuned, if_center)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tone_peaks_at_expected_bin() {
        let k = 128; // 6 kHz
        let s: Vec<f32> = (0..N).map(|i| (2.0 * PI * k as f32 * i as f32 / N as f32).sin()).collect();
        let db = Fft::new().spectrum_db(&s);
        let peak = (0..BINS).max_by(|&a, &b| db[a].total_cmp(&db[b])).unwrap();
        assert_eq!(peak, k);
        assert!(db[k] - db[k + 20] > 60.0);
    }
    #[test]
    fn rf_axis_from_tuned_frequency() {
        // IF中心12 kHzが設定周波数、IF 0 Hzは12 kHz下
        assert_eq!(rf_hz(145_000_000, 12_000.0, 12_000.0), 145_000_000.0);
        assert_eq!(rf_hz(145_000_000, 12_000.0, 0.0), 144_988_000.0);
        assert_eq!(rf_hz(7_100_000, 12_020.0, 15_020.0), 7_103_000.0);
        assert_eq!(
            rf_ticks(145_000_000, 12_000.0),
            vec![144_990_000, 144_995_000, 145_000_000, 145_005_000, 145_010_000]
        );
        let t = rf_ticks(7_101_234, 12_000.0);
        assert_eq!((t[0], *t.last().unwrap()), (7_090_000, 7_110_000));
    }
}
