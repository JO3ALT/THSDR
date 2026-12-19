use std::{
    io,
    time::{Duration, Instant},
};
// Wire format reconstructed in THD75/analysis/TH-D75_serial_protocol_ja.md.
pub const MAX_HZ: u64 = 9_999_999_999;

pub fn query(band: u8) -> String {
    assert!(band <= 1);
    format!("FQ {}\r", band)
}

pub fn set(band: u8, hz: u64) -> Result<String, String> {
    if band > 1 || hz > MAX_HZ {
        return Err("Band or frequency outside wire format".into());
    }
    Ok(format!("FQ {},{:010}\r", band, hz))
}

/// Decimal MHz, without floating point rounding or exponent syntax.
pub fn parse_mhz(text: &str) -> Result<u64, String> {
    let (whole, fraction) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 6
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Enter MHz with at most six decimal places".into());
    }
    let whole = whole.parse::<u64>().map_err(|_| "Frequency too large")?;
    let fraction = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u64>().map_err(|_| "Invalid frequency")?
            * 10_u64.pow(6 - fraction.len() as u32)
    };
    whole
        .checked_mul(1_000_000)
        .and_then(|v| v.checked_add(fraction))
        .filter(|v| *v <= MAX_HZ)
        .ok_or_else(|| "Frequency exceeds ten Hz digits".into())
}

pub fn response(line: &[u8], band: u8) -> Option<u64> {
    let text = std::str::from_utf8(line).ok()?;
    let args = text.strip_prefix("FQ ")?;
    let (b, hz) = args.split_once(',')?;
    if b != band.to_string() || hz.len() != 10 || !hz.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    hz.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn documented_frames() {
        assert_eq!(
            set(1, 145_000_000).unwrap().as_bytes(),
            b"FQ 1,0145000000\r"
        );
        assert_eq!(query(0), "FQ 0\r");
        assert_eq!(response(b"FQ 1,0145000000", 1), Some(145_000_000));
        for line in [
            b"FQ 0,0145000000".as_slice(),
            b"MD 1,4",
            b"FQ 1,145000000",
            b"FQ 1,014500000x",
        ] {
            assert_eq!(response(line, 1), None);
        }
    }
    #[test]
    fn exact_mhz_and_limits() {
        assert_eq!(parse_mhz("14.074001"), Ok(14_074_001));
        assert_eq!(parse_mhz("0.000001"), Ok(1));
        assert_eq!(parse_mhz("9999.999999"), Ok(MAX_HZ));
        for text in [
            "",
            "-1",
            "1e2",
            "1.0000001",
            "10000",
            "1.2.3",
            "18446744073709551615",
        ] {
            assert!(parse_mhz(text).is_err(), "{}", text);
        }
        assert!(set(2, 1).is_err());
        assert!(set(0, MAX_HZ + 1).is_err());
    }
}

// Buffer partial frames across reads; notifications for other commands/bands
// do not satisfy a frequency request. Bound memory even for malformed input.
pub fn read_frequency<R: std::io::Read + ?Sized>(
    port: &mut R,
    buffer: &mut Vec<u8>,
    band: u8,
) -> Result<u64, String> {
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        while let Some(end) = buffer.iter().position(|b| *b == b'\r') {
            let frame: Vec<u8> = buffer.drain(..=end).collect();
            let line = &frame[..frame.len() - 1];
            if line == b"N" || line == b"?" {
                return Err("Radio rejected command".into());
            }
            if let Some(hz) = response(line, band) {
                return Ok(hz);
            }
        }
        let mut chunk = [0; 256];
        match port.read(&mut chunk) {
            Ok(0) => return Err("Serial connection closed".into()),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                ()
            }
            Err(e) => return Err(e.to_string()),
        }
        if buffer.len() > 4096 {
            return Err("Oversized serial frame".into());
        }
    }
    Err("No matching FQ response (timeout)".into())
}

/// TH-D75の通常ステップ（SFの番号順、Hz）。8.33 kHzは8333 Hzとして扱う。
pub const STEP_TABLE: [u64; 12] = [
    5_000, 6_250, 8_333, 9_000, 10_000, 12_500, 15_000, 20_000, 25_000, 30_000, 50_000, 100_000,
];
/// FINEモード（Bバンドのみ、AM/LSB/USB/CW）のステップ（FSの番号順、Hz）
pub const FINE_TABLE: [u64; 4] = [20, 100, 500, 1_000];
/// UIで選べるステップ（FINE → 通常の順）
pub fn all_steps() -> Vec<u64> {
    FINE_TABLE
        .iter()
        .chain(STEP_TABLE.iter())
        .copied()
        .collect()
}

/// コマンドを送り、prefixで始まる応答の残りを返す。拒否（N、?）やタイムアウトはNone。
pub fn ask<P: std::io::Read + std::io::Write + ?Sized>(
    port: &mut P,
    command: &str,
    prefix: &str,
) -> Option<String> {
    port.write_all(format!("{}\r", command).as_bytes()).ok()?;
    let mut buffer = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        while let Some(end) = buffer.iter().position(|b| *b == b'\r') {
            let frame: Vec<u8> = buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&frame[..frame.len() - 1]).to_string();
            if let Some(rest) = line.strip_prefix(prefix) {
                return Some(rest.to_string());
            }
            if line == "N" || line == "?" {
                return None;
            }
        }
        let mut chunk = [0; 256];
        match port.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                ()
            }
            Err(_) => return None,
        }
        if buffer.len() > 4096 {
            return None;
        }
    }
    None
}

/// 操作バンド（BC）。0=A、1=B。
pub fn query_operating_band<P: std::io::Read + std::io::Write + ?Sized>(
    port: &mut P,
) -> Option<u8> {
    ask(port, "BC", "BC ")?.trim().parse().ok()
}

/// USB音声をIF出力にする（IO 1）。Bバンド・シングルバンド表示・メニューNo.102「IF」でないと拒否される。
pub fn set_if_output<P: std::io::Read + std::io::Write + ?Sized>(port: &mut P) -> bool {
    ask(port, "IO 1", "IO ").as_deref() == Some("1")
}

/// 実際のステップ（Hz）。FINEモードがオンならFINEステップ。
pub fn query_step<P: std::io::Read + std::io::Write + ?Sized>(
    port: &mut P,
    band: u8,
) -> Option<u64> {
    if band == 1 && ask(port, "FT", "FT ").as_deref() == Some("1") {
        let n: usize = ask(port, "FS", "FS ")?.trim().parse().ok()?;
        return FINE_TABLE.get(n).copied();
    }
    let n = usize::from_str_radix(
        ask(port, &format!("SF {}", band), &format!("SF {},", band))?.trim(),
        16,
    )
    .ok()?;
    STEP_TABLE.get(n).copied()
}

/// ステップを設定し、読み戻した実際のステップを返す。
pub fn set_step<P: std::io::Read + std::io::Write + ?Sized>(
    port: &mut P,
    band: u8,
    hz: u64,
) -> Option<u64> {
    if let Some(i) = FINE_TABLE
        .iter()
        .position(|&s| s == hz)
        .filter(|_| band == 1)
    {
        // FINEモードにしてからFINEステップを選ぶ（FMなどでは拒否される）
        if ask(port, "FT 1", "FT ").as_deref() == Some("1") {
            ask(port, &format!("FS {}", i), "FS ");
        }
    } else if let Some(i) = STEP_TABLE.iter().position(|&s| s == hz) {
        if band == 1 {
            ask(port, "FT 0", "FT ");
        }
        ask(
            port,
            &format!("SF {},{:X}", band, i),
            &format!("SF {},", band),
        );
    }
    query_step(port, band)
}

/// 無線機のモード（MD）。0=FM 1=DV 2=AM 3=LSB 4=USB 5=CW
pub fn query_mode<P: std::io::Read + std::io::Write + ?Sized>(
    port: &mut P,
    band: u8,
) -> Option<u8> {
    ask(port, &format!("MD {}", band), &format!("MD {},", band))?
        .trim()
        .parse()
        .ok()
}

pub fn set_mode<P: std::io::Read + std::io::Write + ?Sized>(
    port: &mut P,
    band: u8,
    mode: u8,
) -> Option<u8> {
    ask(
        port,
        &format!("MD {},{}", band, mode),
        &format!("MD {},", band),
    );
    query_mode(port, band)
}

pub fn mode_name(mode: u8) -> &'static str {
    match mode {
        0 => "FM",
        1 => "DV",
        2 => "AM",
        3 => "LSB",
        4 => "USB",
        5 => "CW",
        _ => "?",
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    struct Chunks(std::collections::VecDeque<Vec<u8>>);
    impl io::Read for Chunks {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            match self.0.pop_front() {
                Some(bytes) => {
                    out[..bytes.len()].copy_from_slice(&bytes);
                    Ok(bytes.len())
                }
                None => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "end")),
            }
        }
    }
    fn chunks(parts: &[&[u8]]) -> Chunks {
        Chunks(parts.iter().map(|p| p.to_vec()).collect())
    }
    #[test]
    fn split_and_coalesced_frames() {
        let mut input = chunks(&[
            b"MD 1,4\rFQ 0,0144000000\rFQ 1,01",
            b"45000000\rFQ 1,0146000000\r",
        ]);
        let mut buffer = Vec::new();
        assert_eq!(read_frequency(&mut input, &mut buffer, 1), Ok(145_000_000));
        assert_eq!(read_frequency(&mut input, &mut buffer, 1), Ok(146_000_000));
    }
    /// 書き込みは捨て、決まった応答を返す模擬ポート
    struct Fake(Chunks);
    impl io::Read for Fake {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.0.read(out)
        }
    }
    impl io::Write for Fake {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn ask_and_step_queries() {
        assert_eq!(
            ask(
                &mut Fake(chunks(&[b"FQ 1,0000783000\rBC 1\r"])),
                "BC",
                "BC "
            ),
            Some("1".into())
        );
        assert_eq!(ask(&mut Fake(chunks(&[b"N\r"])), "IO 1", "IO "), None);
        // FINEオン、FS 1 → 100 Hz
        assert_eq!(
            query_step(&mut Fake(chunks(&[b"FT 1\r", b"FS 1\r"])), 1),
            Some(100)
        );
        // FINEオフ、SF 1,3 → 9 kHz
        assert_eq!(
            query_step(&mut Fake(chunks(&[b"FT 0\r", b"SF 1,3\r"])), 1),
            Some(9_000)
        );
        assert_eq!(
            query_step(&mut Fake(chunks(&[b"FT 0\r", b"SF 1,B\r"])), 1),
            Some(100_000)
        );
        assert_eq!(query_mode(&mut Fake(chunks(&[b"MD 1,3\r"])), 1), Some(3));
    }
    #[test]
    fn reject_and_disconnect() {
        assert!(read_frequency(&mut chunks(&[b"N\r"]), &mut Vec::new(), 1)
            .unwrap_err()
            .contains("rejected"));
        assert!(read_frequency(&mut chunks(&[b"FQ 1,01"]), &mut Vec::new(), 1).is_err());
    }
}
