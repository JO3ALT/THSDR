//! Independent terminal UI: cargo run --example radio_ui -- COM5
#[path = "radio_ui/demo.rs"]
mod demo;
#[path = "radio_ui/dsp.rs"]
mod dsp;
#[path = "radio_ui/options.rs"]
mod options;
#[path = "radio_ui/protocol.rs"]
mod protocol;

use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{self, ClearType},
};
use interprocess::local_socket::LocalSocketListener;
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};
use std::{
    io::{self, Read, Write},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

enum Request {
    Read(u8),
    Set(u8, u64),
}
enum Update {
    Frequency(u8, u64),
    Status(String),
    Rssi(f32),
    Done,
}

fn exchange(
    port: &mut dyn SerialPort,
    buffer: &mut Vec<u8>,
    request: Request,
    tx: &Sender<Update>,
) -> Result<(), String> {
    let (band, expected) = match request {
        Request::Read(band) => (band, None),
        Request::Set(band, hz) => (band, Some(hz)),
    };
    buffer.clear();
    port.clear(serialport::ClearBuffer::Input)
        .map_err(|e| e.to_string())?;
    if let Some(hz) = expected {
        port.write_all(protocol::set(band, hz)?.as_bytes())
            .map_err(|e| e.to_string())?;
        // Some firmware may not acknowledge setters. A timeout is followed by
        // an explicit query; a negative response or transport failure is not.
        match protocol::read_frequency(port, buffer, band) {
            Ok(_) => (),
            Err(e) if e == "No matching FQ response (timeout)" => (),
            Err(e) => return Err(e),
        }
    }
    buffer.clear();
    port.write_all(protocol::query(band).as_bytes())
        .map_err(|e| e.to_string())?;
    let hz = protocol::read_frequency(port, buffer, band)?;
    let _ = tx.send(Update::Frequency(band, hz));
    if expected.is_some() && expected != Some(hz) {
        return Err(format!("Readback differs: {:.6} MHz", hz as f64 / 1e6));
    }
    let _ = tx.send(Update::Status("Frequency read back from radio".into()));
    Ok(())
}

fn radio_worker(mut port: Box<dyn SerialPort>, rx: Receiver<Request>, tx: Sender<Update>) {
    let mut buffer = Vec::new();
    for request in rx {
        if let Err(e) = exchange(port.as_mut(), &mut buffer, request, &tx) {
            let _ = tx.send(Update::Status(e));
        }
        let _ = tx.send(Update::Done);
    }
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
    if args.is_empty() || args.iter().any(|a| a == "--help") {
        println!(
            "Usage: cargo run --example radio_ui -- COM5 [--no-rssi] [--no-init]\n\
            UI only: cargo run --example radio_ui -- --demo [--no-rssi]\n\
            Demo simulates frequency and RSSI; no serial port or RSSI socket is opened.\n\
            Serial: 115200 8N1, no flow control, DTR/RTS enabled.\n\
            RSSI listener: /tmp/rssi (run RSSI rssi in thsdr after starting UI)."
        );
        return Ok(());
    }
    let options = options::Options::parse(&args)?;
    let (updates, incoming) = mpsc::channel();
    let (requests, commands) = mpsc::channel();
    let connection_label = if options.demo {
        "DEMO - simulated radio / RSSI".to_string()
    } else {
        options.port.clone().unwrap()
    };
    if options.demo {
        thread::spawn(move || demo::run(commands, updates, options.rssi));
    } else {
        let mut port = serialport::new(options.port.as_deref().unwrap(), 115_200)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(StopBits::One)
            .flow_control(FlowControl::None)
            .timeout(Duration::from_millis(100))
            .open()?;
        port.write_data_terminal_ready(true)?;
        port.write_request_to_send(true)?;
        if options.initialize {
            // Exact ARFC-D75 initialization sequence from the supplied analysis.
            port.write_all(b"\r\r")?;
            thread::sleep(Duration::from_millis(300));
            port.write_all(b"\x03\r\rTC 1\r\r\r")?;
        }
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
        thread::spawn(move || radio_worker(port, commands, updates));
    }
    let _screen = Screen::enter()?;
    let mut band = 1u8;
    let mut frequencies = [None; 2];
    let steps = [1u64, 10, 20, 100, 500, 1_000, 5_000, 10_000, 100_000];
    let mut step = 5;
    let mut input = String::new();
    let mut status = "Reading band B...".to_string();
    let mut rssi = None;
    let mut busy = true;
    let mut dsp_mode = dsp::DspMode::new();
    let mut spectrum_sent: Option<u64> = None;
    let mut dsp_status = if options.demo {
        "DEMO: not sent to thsdr".to_string()
    } else {
        "not sent (m/b to send)".to_string()
    };
    requests.send(Request::Read(band))?;
    loop {
        for update in incoming.try_iter() {
            match update {
                Update::Frequency(b, hz) => frequencies[b as usize] = Some(hz),
                Update::Status(s) => status = s,
                Update::Rssi(value) => rssi = Some((value, Instant::now())),
                Update::Done => busy = false,
            }
        }
        // 表示中バンドの読み戻し周波数をスペクトラム表示へ送る。
        // 表示が後から起動しても届くよう、成功するまで毎周期試す。
        if let Some(hz) = frequencies[band as usize] {
            if spectrum_sent != Some(hz) && dsp::notify_spectrum(hz).is_ok() {
                spectrum_sent = Some(hz);
            }
        }
        let frequency = frequencies[band as usize]
            .map(|hz| format!("{:.6} MHz", hz as f64 / 1e6))
            .unwrap_or_else(|| "unknown".into());
        let meter = match rssi {
            Some((v, at)) if at.elapsed() < Duration::from_secs(2) => {
                let bars = if v > 0.0 {
                    (v / 1e-10_f32).log10().round().max(0.0).min(11.0) as usize
                } else {
                    0
                };
                format!("{:<11}  {:.3e}", "#".repeat(bars), v)
            }
            _ => "waiting / stale".into(),
        };
        execute!(
            io::stdout(),
            cursor::MoveTo(0, 0),
            terminal::Clear(ClearType::All)
        )?;
        print!(
            "THSDR Radio UI  |  {}\r\n\r\nBand: {}    Readback: {}\r\n\
            Step: {} Hz    RSSI: {}\r\n\
            THSDR demod: {}    ({})\r\n\r\nFrequency input (MHz): {}\r\n\r\n\
            Enter: set   Up/Down: tune   [/]: step   Tab: A/B\r\n\
            m: demod mode   b: bandwidth   s: resend   w: IF to spectrum\r\n\
            r: refresh   Esc: clear   q/Ctrl-C: quit\r\n\r\n{}{}\r\n",
            connection_label,
            if band == 0 { "A" } else { "B" },
            frequency,
            steps[step],
            meter,
            dsp_mode.label(),
            dsp_status,
            input,
            if busy { "[Busy] " } else { "" },
            status
        );
        io::stdout().flush()?;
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
                KeyCode::Char('[') => step = step.saturating_sub(1),
                KeyCode::Char(']') => step = (step + 1).min(steps.len() - 1),
                KeyCode::Tab if !busy => {
                    band = 1 - band;
                    input.clear();
                    request = Some(Request::Read(band));
                }
                KeyCode::Char(c @ ('m' | 'b' | 's' | 'w')) => {
                    let command = match c {
                        'm' => {
                            dsp_mode.next_mode();
                            dsp_mode.command()
                        }
                        'b' => {
                            dsp_mode.next_width();
                            dsp_mode.command()
                        }
                        's' => dsp_mode.command(),
                        _ => "IFOUT ifout".to_string(),
                    };
                    dsp_status = if options.demo {
                        format!("DEMO: not sent ({})", command)
                    } else {
                        match dsp::send(&command) {
                            Ok(()) => format!("sent: {}", command),
                            Err(e) => e,
                        }
                    };
                }
                KeyCode::Char('r') if !busy => request = Some(Request::Read(band)),
                KeyCode::Enter if !busy => match protocol::parse_mhz(&input) {
                    Ok(hz) => {
                        request = Some(Request::Set(band, hz));
                        input.clear();
                    }
                    Err(e) => status = e,
                },
                KeyCode::Up | KeyCode::Down if !busy => {
                    if let Some(hz) = frequencies[band as usize] {
                        let next = if key.code == KeyCode::Up {
                            hz.checked_add(steps[step])
                        } else {
                            hz.checked_sub(steps[step])
                        };
                        match next.filter(|v| *v <= protocol::MAX_HZ) {
                            Some(hz) => request = Some(Request::Set(band, hz)),
                            None => status = "Frequency outside wire format".into(),
                        }
                    } else {
                        status = "Read frequency first (r)".into();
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
    Ok(())
}
