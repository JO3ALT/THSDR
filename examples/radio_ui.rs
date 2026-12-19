//! 端末UI（Lazarus版GUIと同じ仕様）: cargo run --release --example radio_ui [-- COMポート]
//! - TH-D75のポートを自動で探す（ポートは開かない）。指定もできる。
//! - 起動時にBバンド・IF出力（IO 1）を確かめ、だめなら理由を出して終了する。
//! - 常にBバンドを操作する。モードは無線機にも設定し、ステップは無線機と双方向に合わせる。
//! - 信号処理部thsdrを子プロセスとして起動・終了する。スペクトラム表示は w キーで起動する。
#[path = "radio_ui/dsp.rs"]
mod dsp;
#[path = "radio_ui/options.rs"]
mod options;
#[path = "radio_ui/protocol.rs"]
mod protocol;

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyModifiers},
    execute, queue,
    style::Print,
    terminal::{self, ClearType},
};
use interprocess::local_socket::LocalSocketListener;
use serialport::{DataBits, FlowControl, Parity, SerialPort, SerialPortType, StopBits};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

/// SDR（IF出力）はBバンドでしか使えない
const BAND: u8 = 1;
/// Sメーターの校正：RSSI（復調前の平均振幅）が何dBFSのときS9とするか。1 S単位は6 dB。
const S9_DBFS: f32 = -60.0;
const DB_PER_S: f32 = 6.0;

enum Request {
    Read,
    Set(u64),
    SetStep(u64),
    SetMode(u8),
}
enum Update {
    Frequency(u64),
    Step(u64),
    Status(String),
    Rssi(f32),
    Thsdr(String),
    Done,
}

fn exchange(
    port: &mut dyn SerialPort,
    buffer: &mut Vec<u8>,
    request: Request,
    tx: &Sender<Update>,
) -> Result<(), String> {
    port.clear(serialport::ClearBuffer::Input)
        .map_err(|e| e.to_string())?;
    let expected = match request {
        Request::Read => None,
        Request::Set(hz) => Some(hz),
        Request::SetStep(hz) => {
            let command = step_command(hz);
            match protocol::set_step(port, BAND, hz) {
                Some(actual) => {
                    let _ = tx.send(Update::Step(actual));
                    let _ = tx.send(Update::Status(if actual == hz {
                        format!("{} -> {}", command, step_label(actual))
                    } else {
                        format!("{} -> refused, step stays {}", command, step_label(actual))
                    }));
                }
                None => return Err(format!("{} -> no answer", command)),
            }
            return Ok(());
        }
        Request::SetMode(mode) => {
            let actual = protocol::set_mode(port, BAND, mode);
            let command = format!("MD {},{}", BAND, mode);
            let _ = tx.send(Update::Status(match actual {
                Some(m) if m == mode => format!("{} -> {}", command, protocol::mode_name(m)),
                Some(m) => format!("{} -> refused, mode stays {}", command, protocol::mode_name(m)),
                None => format!("{} -> no answer", command),
            }));
            // モードで使えるステップが変わるので読み直す
            if let Some(step) = protocol::query_step(port, BAND) {
                let _ = tx.send(Update::Step(step));
            }
            return Ok(());
        }
    };
    buffer.clear();
    // 表示用のコマンド（末尾のCRを除く）
    let command = match expected {
        Some(hz) => protocol::set(BAND, hz)?,
        None => protocol::query(BAND),
    };
    let command = command.trim_end().to_string();
    if let Some(hz) = expected {
        port.write_all(protocol::set(BAND, hz)?.as_bytes())
            .map_err(|e| format!("{} -> {}", command, e))?;
        // 設定コマンドに応答しない機種もあるため、タイムアウトなら問い合わせへ進む
        match protocol::read_frequency(port, buffer, BAND) {
            Ok(_) => (),
            Err(e) if e == "No matching FQ response (timeout)" => (),
            Err(e) => return Err(format!("{} -> {}", command, e)),
        }
    }
    buffer.clear();
    port.write_all(protocol::query(BAND).as_bytes())
        .map_err(|e| format!("{} -> {}", command, e))?;
    let hz = protocol::read_frequency(port, buffer, BAND).map_err(|e| format!("{} -> {}", command, e))?;
    let _ = tx.send(Update::Frequency(hz));
    if let Some(step) = protocol::query_step(port, BAND) {
        let _ = tx.send(Update::Step(step));
    }
    // 無線機は自分のステップの刻みに合わせるので、設定値と違っても誤りではない
    let _ = tx.send(Update::Status(match expected {
        Some(want) if want != hz => {
            format!("{} -> {:.6} MHz (rounded to radio step)", command, hz as f64 / 1e6)
        }
        _ => format!("{} -> {:.6} MHz", command, hz as f64 / 1e6),
    }));
    Ok(())
}

fn radio_worker(mut port: Box<dyn SerialPort>, rx: Receiver<Request>, tx: Sender<Update>) {
    let mut buffer = Vec::new();
    // 無線機とのやり取りのメッセージには時刻を付ける（結果が前と同じでも、読み直したことがわかる）
    let (stamped, results) = mpsc::channel();
    let forward = tx.clone();
    thread::spawn(move || {
        for update in results {
            let update = match update {
                Update::Status(s) => Update::Status(format!("{} {}", clock(), s)),
                other => other,
            };
            if forward.send(update).is_err() {
                break;
            }
        }
    });
    for request in rx {
        if let Err(e) = exchange(port.as_mut(), &mut buffer, request, &stamped) {
            let _ = stamped.send(Update::Status(e));
        }
        let _ = stamped.send(Update::Done);
    }
}

/// 現在時刻（時:分:秒）。標準ライブラリだけで計算する。
fn clock() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // 日本時間（UTC+9）で表示する
    let t = (secs + 9 * 3600) % 86_400;
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// ステップ設定で送るコマンド（表示用）
fn step_command(hz: u64) -> String {
    if let Some(i) = protocol::FINE_TABLE.iter().position(|&s| s == hz) {
        format!("FT 1 / FS {}", i)
    } else if let Some(i) = protocol::STEP_TABLE.iter().position(|&s| s == hz) {
        format!("FT 0 / SF {},{:X}", BAND, i)
    } else {
        format!("step {}", hz)
    }
}

fn step_label(hz: u64) -> String {
    match hz {
        8_333 => "8.33 kHz".into(),
        h if h < 1_000 => format!("{} Hz", h),
        h if h % 1_000 == 0 => format!("{} kHz", h / 1_000),
        h => format!("{} kHz", h as f64 / 1e3),
    }
}

/// ポート名の末尾の数字（並べ替え用）
fn port_number(name: &str) -> u32 {
    let digits: String = name
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits
        .chars()
        .rev()
        .collect::<String>()
        .parse()
        .unwrap_or(u32::MAX)
}

/// TH-D75のシリアルポートを探す。ポートは開かない（開閉で無線機のUSB音声が途切れるため）。
fn find_radio_port() -> Option<String> {
    // Linux: udevが作る /dev/serial/by-id/ の名前に機種名が入る
    #[cfg(unix)]
    if let Ok(entries) = std::fs::read_dir("/dev/serial/by-id") {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .to_uppercase()
                .contains("TH-D75")
            {
                if let Ok(path) = std::fs::canonicalize(entry.path()) {
                    return Some(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    // Windows: USBのVID/PID（JVCケンウッド 0x2166 / TH-D75 0x9023）か製品名で探す
    let mut ports: Vec<_> = serialport::available_ports()
        .ok()?
        .into_iter()
        .filter(|p| match &p.port_type {
            SerialPortType::UsbPort(u) => {
                (u.vid == 0x2166 && u.pid == 0x9023)
                    || u.product
                        .as_deref()
                        .is_some_and(|s| s.to_uppercase().contains("TH-D75"))
            }
            _ => false,
        })
        .map(|p| p.port_name)
        .collect();
    ports.sort_by_key(|p| port_number(p));
    ports.into_iter().next()
}

/// 無線機に接続し、SDRが使える状態（Bバンド・IF出力）かを確かめる
fn connect(name: &str, initialize: bool) -> Result<Box<dyn SerialPort>, String> {
    let mut port = serialport::new(name, 115_200)
        .data_bits(DataBits::Eight)
        .parity(Parity::None)
        .stop_bits(StopBits::One)
        .flow_control(FlowControl::None)
        .timeout(Duration::from_millis(100))
        .open()
        .map_err(|e| format!("Cannot open {}: {}", name, e))?;
    port.write_data_terminal_ready(true)
        .map_err(|e| e.to_string())?;
    port.write_request_to_send(true)
        .map_err(|e| e.to_string())?;
    if initialize {
        // ARFC-D75の初期化列。応答（'?'が複数）は遅れて届くので読み捨てる。
        let _ = port.write_all(b"\r\r");
        thread::sleep(Duration::from_millis(300));
        let _ = port.write_all(b"\x03\r\rTC 1\r\r\r");
        let mut sink = [0u8; 256];
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut quiet = Instant::now();
        while Instant::now() < deadline && quiet.elapsed() < Duration::from_millis(300) {
            if matches!(port.read(&mut sink), Ok(n) if n > 0) {
                quiet = Instant::now();
            }
        }
        let _ = port.clear(serialport::ClearBuffer::Input);
    }
    match protocol::query_operating_band(port.as_mut()) {
        Some(1) => (),
        Some(_) => {
            return Err(
                "The radio's operating band is A. SDR works only on band B.\n\
                Select band B on the radio and start again."
                    .into(),
            )
        }
        None => {
            return Err(format!(
                "No answer from the radio on {} (BC). Check power and USB cable.",
                name
            ))
        }
    }
    if !protocol::set_if_output(port.as_mut()) {
        return Err("The radio refused IF output (IO 1).\n\
            Set single-band display and menu No.102 to \"IF\" on the radio, then start again."
            .into());
    }
    Ok(port)
}

/// target/release の下の実行ファイルを探す（radio_uiは target/release/examples にある）
fn find_target(sub: &[&str]) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let examples = exe.parent()?;
    let mut candidates = vec![examples.parent()?.to_path_buf(), examples.to_path_buf()];
    candidates
        .iter_mut()
        .for_each(|c| sub.iter().for_each(|s| c.push(s)));
    candidates.into_iter().find(|p| p.exists())
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.to_string()
    }
}

/// thsdrを子プロセスとして起動する。出力は1行ずつ Update::Thsdr で届く。
fn start_thsdr(tx: &Sender<Update>) -> Result<(Child, ChildStdin), String> {
    let exe =
        find_target(&[&exe_name("thsdr")]).ok_or("thsdr not found (cargo build --release)")?;
    let mut child = Command::new(&exe)
        .current_dir(exe.parent().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start thsdr: {}", e))?;
    for out in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(Update::Thsdr(line)).is_err() {
                    break;
                }
            }
        });
    }
    let stdin = child.stdin.take().ok_or("thsdr stdin unavailable")?;
    Ok((child, stdin))
}

/// EXITを送って終了を待ち、終わらなければ強制終了する
fn stop_thsdr(mut child: Child, mut stdin: ChildStdin) {
    let _ = stdin.write_all(b"EXIT\n");
    drop(stdin);
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 動いているか（起動していない・終了済みならfalse）
fn running(child: &mut Option<Child>) -> bool {
    child
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
}

fn start_spectrum() -> Result<Child, String> {
    let exe = find_target(&["examples", &exe_name("spectrum")])
        .ok_or("spectrum not found (cargo build --release --example spectrum)")?;
    Command::new(&exe)
        .current_dir(exe.parent().unwrap())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Cannot start spectrum: {}", e))
}

/// S9からのdB値
fn meter_db(rssi: f32) -> f32 {
    if rssi > 0.0 {
        20.0 * rssi.log10() - S9_DBFS
    } else {
        -9.0 * DB_PER_S
    }
}

/// バーの上に置く目盛り（バーの「[」の分、1文字右にずらす）
fn meter_scale() -> String {
    let mut line = vec![b' '; 46];
    for (label, db) in [("1", -48.0), ("3", -36.0), ("5", -24.0), ("7", -12.0), ("9", 0.0), ("+20", 20.0), ("+40", 40.0), ("+60", 60.0)] {
        let end = (1 + meter_pos(db)).max(label.len());
        line[end - label.len()..end].copy_from_slice(label.as_bytes());
    }
    String::from_utf8(line).unwrap().trim_end().to_string()
}

fn meter_text(db: f32) -> String {
    if db <= 0.0 {
        format!("S{}", (9.0 + db / DB_PER_S).round().clamp(0.0, 9.0) as i32)
    } else {
        format!("S9+{} dB", db.round() as i32)
    }
}

/// バー上の位置（0〜40文字）。S0〜S9が左24文字、+60 dBまでが右16文字。
fn meter_pos(db: f32) -> usize {
    let pos = if db <= 0.0 {
        24.0 * (db + 9.0 * DB_PER_S) / (9.0 * DB_PER_S)
    } else {
        24.0 + 16.0 * db / 60.0
    };
    pos.round().clamp(0.0, 40.0) as usize
}

/// 幅40文字のバー
fn meter_bar(db: f32) -> String {
    let n = meter_pos(db);
    let over = n.saturating_sub(24);
    format!(
        "{}{}{}",
        "#".repeat(n - over),
        "+".repeat(over),
        ".".repeat(40 - n)
    )
}

struct Screen;
impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(io::stdout(), terminal::EnterAlternateScreen, cursor::Hide)?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(io::stdout(), cursor::Show, terminal::LeaveAlternateScreen);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help") {
        println!(
            "Usage: cargo run --release --example radio_ui -- [PORT] [--no-rssi] [--no-init]\n\
            PORT: serial port of the TH-D75 (found automatically if omitted).\n\
            The radio must be on band B, single-band display, menu No.102 \"IF\".\n\
            thsdr is started as a child process; key w starts the spectrum display."
        );
        return Ok(());
    }
    let options = options::Options::parse(&args)?;
    let port_name = match options.port.clone().or_else(find_radio_port) {
        Some(p) => p,
        None => {
            eprintln!("TH-D75 not found. Check power and USB cable.");
            std::process::exit(1);
        }
    };
    let mut port = match connect(&port_name, options.initialize) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}\nExiting.", e);
            std::process::exit(1);
        }
    };

    // 接続時のモード：無線機がAM/LSB/USBならUIをそれに合わせ、それ以外なら無線機に設定する
    let mut dsp_mode = dsp::DspMode::new();
    let mut status = format!("Connected to {}", port_name);
    match protocol::query_mode(port.as_mut(), BAND) {
        Some(2) if dsp_mode.radio_mode() == 2 => (),
        Some(2) => dsp_mode.set_mode(0),
        Some(4) => dsp_mode.set_mode(1),
        Some(3) => dsp_mode.set_mode(2),
        _ => {
            let want = dsp_mode.radio_mode();
            if protocol::set_mode(port.as_mut(), BAND, want) != Some(want) {
                status = "Could not set the radio mode".into();
            }
        }
    }

    let (updates, incoming) = mpsc::channel();
    let (requests, commands) = mpsc::channel();
    if options.rssi {
        let listener = LocalSocketListener::bind("/tmp/rssi")?;
        let tx = updates.clone();
        thread::spawn(move || loop {
            match listener.accept() {
                Ok(mut socket) => {
                    let mut bytes = [0; 4];
                    if socket.read_exact(&mut bytes).is_ok() {
                        let value = f32::from_ne_bytes(bytes);
                        if value.is_finite()
                            && value >= 0.0
                            && tx.send(Update::Rssi(value)).is_err()
                        {
                            break;
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Update::Status(format!("RSSI: {}", e)));
                    break;
                }
            }
        });
    }
    let mut thsdr = match start_thsdr(&updates) {
        Ok(t) => Some(t),
        Err(e) => {
            status = e;
            None
        }
    };
    {
        let tx = updates.clone();
        thread::spawn(move || radio_worker(port, commands, tx));
    }

    let _screen = Screen::enter()?;
    let steps = protocol::all_steps();
    let mut step = steps.iter().position(|&s| s == 5_000).unwrap();
    let mut frequency: Option<u64> = None;
    let mut input = String::new();
    let mut rssi: Option<(f32, Instant)> = None;
    let mut rssi_asked = Instant::now();
    let mut busy = true;
    let mut spectrum: Option<Child> = None;
    let mut spectrum_sent: Option<u64> = None;
    let mut dsp_status = "starting thsdr...".to_string();
    // thsdrが起動して約1秒後に初期設定を送る
    let mut thsdr_sync_at = Some(Instant::now() + Duration::from_secs(1));
    let mut ifout_at: Option<Instant> = None;
    let mut last_frame = String::new();
    requests.send(Request::Read)?;

    let send_thsdr = |thsdr: &mut Option<(Child, ChildStdin)>, command: &str| -> String {
        // 子プロセスのthsdrには標準入力で、なければコマンド用パイプで送る
        let sent = thsdr
            .as_mut()
            .is_some_and(|(_, stdin)| stdin.write_all(format!("{}\n", command).as_bytes()).is_ok());
        if sent {
            return format!("sent: {}", command);
        }
        match dsp::send(command) {
            Ok(()) => format!("sent: {}", command),
            Err(e) => e,
        }
    };

    loop {
        for update in incoming.try_iter() {
            match update {
                Update::Frequency(hz) => frequency = Some(hz),
                Update::Step(hz) => {
                    if let Some(i) = steps.iter().position(|&s| s == hz) {
                        step = i;
                    }
                }
                Update::Status(s) => status = s,
                Update::Rssi(value) => rssi = Some((value, Instant::now())),
                Update::Thsdr(line) => {
                    // thsdrのメッセージもメッセージ行に出す（次のメッセージで書き直される）
                    if line != "OK" {
                        status = format!("thsdr: {}", line);
                    }
                }
                Update::Done => busy = false,
            }
        }
        if thsdr_sync_at.is_some_and(|t| Instant::now() >= t) {
            thsdr_sync_at = None;
            dsp_status = send_thsdr(&mut thsdr, &dsp_mode.command());
            if options.rssi {
                send_thsdr(&mut thsdr, "RSSI rssi");
                rssi_asked = Instant::now();
            }
        }
        // w で起動したスペクトラム表示が待ち受けを作ってからIFOUTを送る
        if ifout_at.is_some_and(|t| Instant::now() >= t) {
            ifout_at = None;
            if running(&mut spectrum) {
                dsp_status = send_thsdr(&mut thsdr, "IFOUT ifout");
            }
        }
        // RSSIが3秒届かなければthsdrに頼み直す（受け口が一時的にふさがることがある）
        let fresh = rssi.is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(2));
        if options.rssi
            && !fresh
            && thsdr_sync_at.is_none()
            && rssi_asked.elapsed() > Duration::from_secs(3)
        {
            send_thsdr(&mut thsdr, "RSSI rssi");
            rssi_asked = Instant::now();
        }
        // 周波数をスペクトラム表示へ送る（表示が後から起動しても届くよう、成功するまで毎周期試す）
        if let Some(hz) = frequency {
            if spectrum_sent != Some(hz)
                && running(&mut spectrum)
                && dsp::notify_spectrum(hz).is_ok()
            {
                spectrum_sent = Some(hz);
            }
        }
        let frequency_text = frequency
            .map(|hz| format!("{:.6} MHz", hz as f64 / 1e6))
            .unwrap_or_else(|| "---.------ MHz".into());
        let meter = match rssi {
            Some((v, _)) if fresh => {
                let db = meter_db(v);
                format!("[{}] {}", meter_bar(db), meter_text(db))
            }
            _ if options.rssi => format!("[{}] waiting", ".".repeat(40)),
            _ => "off (--no-rssi)".into(),
        };
        let frame = format!(
            "THSDR Radio UI  |  {}  |  band B\r\n\r\n\
            Frequency: {}    Step: {}\r\n\r\n\
            S-meter\r\n{}\r\n{}\r\n\r\n\
            THSDR demod: {}    ({})\r\n\r\n\
            Frequency input (MHz): {}\r\n\r\n\
            Enter: set   Up/Down: tune   [/]: step   r: read radio frequency\r\n\
            m: demod mode   b: bandwidth   w: start spectrum / IF out\r\n\
            Esc: clear   q/Ctrl-C: quit\r\n\r\n{}{}",
            port_name,
            frequency_text,
            step_label(steps[step]),
            meter_scale(),
            meter,
            dsp_mode.label(),
            dsp_status,
            input,
            if busy { "[Busy] " } else { "" },
            status
        );
        // 内容が変わったときだけ描き直す。画面全体は消さず、行ごとに上書きして行末だけ消す（ちらつき防止）
        if frame != last_frame {
            let mut out = io::stdout();
            queue!(out, cursor::MoveTo(0, 0))?;
            for line in frame.split("\r\n") {
                queue!(out, Print(line), terminal::Clear(ClearType::UntilNewLine), Print("\r\n"))?;
            }
            queue!(out, terminal::Clear(ClearType::FromCursorDown))?;
            out.flush()?;
            last_frame = frame;
        }
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        if let Event::Key(key) = event::read()? {
            if key.code == KeyCode::Char('q')
                || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
            {
                break;
            }
            let mut request = None;
            match key.code {
                KeyCode::Char(c) if c.is_ascii_digit() || c == '.' => {
                    if input.len() < 24 {
                        input.push(c);
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Esc => input.clear(),
                // ステップを変えたら無線機にも設定し、実際の値に合わせる（Update::Step）
                KeyCode::Char('[') if !busy && step > 0 => {
                    request = Some(Request::SetStep(steps[step - 1]))
                }
                KeyCode::Char(']') if !busy && step + 1 < steps.len() => {
                    request = Some(Request::SetStep(steps[step + 1]))
                }
                KeyCode::Char('m') if !busy => {
                    dsp_mode.next_mode();
                    dsp_status = send_thsdr(&mut thsdr, &dsp_mode.command());
                    request = Some(Request::SetMode(dsp_mode.radio_mode()));
                }
                KeyCode::Char('b') => {
                    dsp_mode.next_width();
                    dsp_status = send_thsdr(&mut thsdr, &dsp_mode.command());
                }
                KeyCode::Char('w') => {
                    if running(&mut spectrum) {
                        dsp_status = send_thsdr(&mut thsdr, "IFOUT ifout");
                    } else {
                        match start_spectrum() {
                            Ok(child) => {
                                spectrum = Some(child);
                                spectrum_sent = None;
                                ifout_at = Some(Instant::now() + Duration::from_secs(1));
                                dsp_status = "spectrum display started".into();
                            }
                            Err(e) => dsp_status = e,
                        }
                    }
                }
                KeyCode::Char('r') if !busy => request = Some(Request::Read),
                KeyCode::Enter if !busy => match protocol::parse_mhz(&input) {
                    Ok(hz) => {
                        request = Some(Request::Set(hz));
                        input.clear();
                    }
                    Err(e) => status = e,
                },
                KeyCode::Up | KeyCode::Down if !busy => {
                    if let Some(hz) = frequency {
                        let next = if key.code == KeyCode::Up {
                            hz.checked_add(steps[step])
                        } else {
                            hz.checked_sub(steps[step])
                        };
                        match next.filter(|v| *v <= protocol::MAX_HZ) {
                            Some(hz) => request = Some(Request::Set(hz)),
                            None => status = "Frequency outside wire format".into(),
                        }
                    } else {
                        status = "Read the radio frequency first (r)".into();
                    }
                }
                _ => (),
            }
            if let Some(request) = request {
                requests.send(request)?;
                busy = true;
                status = "Waiting for radio...".into();
            }
        }
    }
    // 終了：thsdrにEXITを送り、スペクトラム表示は動いているときだけ止める
    if let Some((child, stdin)) = thsdr.take() {
        stop_thsdr(child, stdin);
    }
    if running(&mut spectrum) {
        if let Some(mut child) = spectrum.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn s_meter_scale() {
        assert_eq!(meter_text(meter_db(10f32.powf(-3.0))), "S9");
        assert_eq!(meter_text(meter_db(10f32.powf(-2.0))), "S9+20 dB");
        assert_eq!(meter_text(meter_db(10f32.powf(-3.6))), "S7");
        assert_eq!(meter_text(meter_db(0.0)), "S0");
        assert_eq!(
            meter_bar(0.0),
            format!("{}{}", "#".repeat(24), ".".repeat(16))
        );
        assert_eq!(
            meter_bar(60.0),
            format!("{}{}", "#".repeat(24), "+".repeat(16))
        );
        assert_eq!(meter_bar(-54.0), ".".repeat(40));
    }
    #[test]
    fn step_labels_and_ports() {
        assert_eq!(step_label(20), "20 Hz");
        assert_eq!(step_label(1_000), "1 kHz");
        assert_eq!(step_label(6_250), "6.25 kHz");
        assert_eq!(step_label(8_333), "8.33 kHz");
        assert_eq!(step_command(100), "FT 1 / FS 1");
        assert_eq!(step_command(100_000), "FT 0 / SF 1,B");
        assert_eq!(port_number("COM12"), 12);
        assert_eq!(port_number("/dev/ttyACM0"), 0);
    }
}
