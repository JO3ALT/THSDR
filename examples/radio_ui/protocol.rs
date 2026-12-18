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
    #[test]
    fn reject_and_disconnect() {
        assert!(read_frequency(&mut chunks(&[b"N\r"]), &mut Vec::new(), 1)
            .unwrap_err()
            .contains("rejected"));
        assert!(read_frequency(&mut chunks(&[b"FQ 1,01"]), &mut Vec::new(), 1).is_err());
    }
}
