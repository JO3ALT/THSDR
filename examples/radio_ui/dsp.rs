//! THSDR信号処理部の復調モード・帯域の選択と、コマンド名前付きパイプへの送信。
//! 無線機本体のモード（MD）は radio_mode() の値をUI側で設定する。
use interprocess::local_socket::LocalSocketStream;
use std::io::Write;

/// thsdr が受け付けるコマンド用名前付きパイプ（src/main.rs と同じ名前）
pub const COMMAND_SOCKET: &str = "/tmp/thsdr_cmd";

/// (表示名, thsdrコマンド, 選択できる帯域[kHz]; 0は帯域制限なし)
const MODES: [(&str, &str, &[i32]); 5] = [
    ("AM", "AM", &[3, 6, 11, 0]),
    ("USB", "USB", &[2, 3, 0]),
    ("LSB", "LSB", &[2, 3, 0]),
    ("AM(USB)", "AMUSB", &[3, 6, 7, 0]),
    ("AM(LSB)", "AMLSB", &[3, 6, 7, 0]),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DspMode {
    mode: usize,
    width: usize,
}

impl DspMode {
    /// thsdrの起動時設定（AM 11 kHz）
    pub fn new() -> Self {
        Self { mode: 0, width: 2 }
    }
    pub fn next_mode(&mut self) {
        self.mode = (self.mode + 1) % MODES.len();
        self.width = 0;
    }
    pub fn next_width(&mut self) {
        self.width = (self.width + 1) % MODES[self.mode].2.len();
    }
    pub fn set_mode(&mut self, mode: usize) {
        if mode < MODES.len() && mode != self.mode {
            self.mode = mode;
            self.width = 0;
        }
    }
    /// 無線機に設定するモード（MD）。AM(USB)・AM(LSB)はthsdr側の復調方式なので無線機はAM。
    pub fn radio_mode(&self) -> u8 {
        [2, 4, 3, 2, 2][self.mode]
    }
    pub fn label(&self) -> String {
        let (name, _, widths) = MODES[self.mode];
        match widths[self.width] {
            0 => format!("{} wide", name),
            khz => format!("{} {} kHz", name, khz),
        }
    }
    /// thsdrのコマンド。帯域制限なしは各モードで「なし」になる値を送る。
    pub fn command(&self) -> String {
        let (_, cmd, widths) = MODES[self.mode];
        let param = match widths[self.width] {
            0 => match cmd {
                "AM" => 14,
                "USB" | "LSB" => 5,
                _ => 9,
            },
            khz => khz,
        };
        format!("{} {}", cmd, param)
    }
}

/// スペクトラム表示が設定周波数を受け取る名前付きパイプ（examples/spectrum.rsと同じ名前）
pub const FREQ_SOCKET: &str = "/tmp/thsdr_freq";

/// 設定周波数をスペクトラム表示に知らせる。表示が起動していなければErr。
pub fn notify_spectrum(hz: u64) -> Result<(), String> {
    let mut stream = LocalSocketStream::connect(FREQ_SOCKET).map_err(|e| e.to_string())?;
    stream
        .write_all(format!("{}\n", hz).as_bytes())
        .map_err(|e| e.to_string())
}

/// 1行のコマンドをthsdrに送る。
pub fn send(command: &str) -> Result<(), String> {
    let mut stream = LocalSocketStream::connect(COMMAND_SOCKET)
        .map_err(|e| format!("thsdr not reachable ({}): {}", COMMAND_SOCKET, e))?;
    stream
        .write_all(format!("{}\n", command).as_bytes())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_match_thsdr_decoder() {
        let mut m = DspMode::new();
        assert_eq!(m.command(), "AM 11");
        m.next_width();
        assert_eq!((m.command(), m.label()), ("AM 14".into(), "AM wide".into()));
        m.next_width();
        assert_eq!(m.command(), "AM 3");
        m.next_mode();
        assert_eq!(
            (m.command(), m.label()),
            ("USB 2".into(), "USB 2 kHz".into())
        );
        m.next_width();
        m.next_width();
        assert_eq!(m.command(), "USB 5");
        m.next_mode();
        m.next_mode();
        assert_eq!(m.command(), "AMUSB 3");
        m.next_mode();
        m.next_width();
        m.next_width();
        m.next_width();
        assert_eq!(m.command(), "AMLSB 9");
        m.next_mode();
        assert_eq!(m.command(), "AM 3");
    }
}
