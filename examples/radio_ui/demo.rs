use super::{Request, Update};
use std::{
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

// Uses the same messages and UI as the hardware worker, without opening a
// serial port or binding the RSSI socket. Frequencies persist for each band.
pub fn run(rx: Receiver<Request>, tx: Sender<Update>, show_rssi: bool) {
    let mut frequencies = [145_000_000u64, 7_100_000];
    let started = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(request) => {
                let band = match request {
                    Request::Read(band) => band,
                    Request::Set(band, hz) => {
                        frequencies[band as usize] = hz;
                        band
                    }
                };
                if tx
                    .send(Update::Frequency(band, frequencies[band as usize]))
                    .is_err()
                {
                    break;
                }
                let _ = tx.send(Update::Status(
                    "DEMO: simulated frequency; no radio connected".into(),
                ));
                let _ = tx.send(Update::Done);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if show_rssi {
            let level = 5.5 + 3.5 * (started.elapsed().as_secs_f32() * 0.8).sin();
            if tx.send(Update::Rssi(1e-10 * 10.0_f32.powf(level))).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readback(rx: &Receiver<Update>) -> (u8, u64) {
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Update::Frequency(band, hz) => {
                assert!(matches!(rx.recv().unwrap(), Update::Status(_)));
                assert!(matches!(rx.recv().unwrap(), Update::Done));
                (band, hz)
            }
            _ => panic!("Expected frequency update"),
        }
    }

    #[test]
    fn independent_band_frequencies_and_shutdown() {
        let (tx, requests) = mpsc::channel();
        let (updates, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || run(requests, updates, false));
        tx.send(Request::Read(1)).unwrap();
        assert_eq!(readback(&rx), (1, 7_100_000));
        tx.send(Request::Set(1, 14_074_001)).unwrap();
        assert_eq!(readback(&rx), (1, 14_074_001));
        tx.send(Request::Read(0)).unwrap();
        assert_eq!(readback(&rx), (0, 145_000_000));
        tx.send(Request::Read(1)).unwrap();
        assert_eq!(readback(&rx), (1, 14_074_001));
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
        drop(tx);
        worker.join().unwrap();
    }

    #[test]
    fn simulated_rssi_without_requests() {
        let (tx, requests) = mpsc::channel();
        let (updates, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || run(requests, updates, true));
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            Update::Rssi(value) => assert!(value.is_finite() && value > 0.0),
            _ => panic!("Expected simulated RSSI"),
        }
        drop(tx);
        worker.join().unwrap();
    }
}
