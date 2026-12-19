// TH-D75のUSB音声入力を2秒録音し、チャンネルごとの帯域別エネルギーを表示する。
// IF（12 kHz中心）と検波音声（〜3 kHz）がどのチャンネルに出ているかの確認用。
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{Arc, Mutex};

fn main() -> Result<(), anyhow::Error> {
    let key = std::env::args().nth(1).unwrap_or_else(|| "ADC1.0".into()).to_lowercase();
    let host = cpal::default_host();
    let dev = host.input_devices()?
        .find(|d| d.name().map(|n| n.to_lowercase().contains(&key)).unwrap_or(false))
        .ok_or_else(|| anyhow::anyhow!("device not found"))?;
    let def = dev.default_input_config()?;
    println!("default: {:?}", def);
    for c in dev.supported_input_configs()? { println!("supported: {:?}", c); }
    let cfg: cpal::StreamConfig = def.into();
    let ch = cfg.channels as usize;
    let rate = cfg.sample_rate.0 as f64;
    println!("device={} channels={} rate={}", dev.name()?, ch, rate);
    let buf = Arc::new(Mutex::new(Vec::<f32>::new()));
    let b2 = buf.clone();
    let stream = dev.build_input_stream(&cfg, move |d: &[f32], _: &_| b2.lock().unwrap().extend_from_slice(d),
        |e| eprintln!("{e:?}"))?;
    stream.play()?;
    std::thread::sleep(std::time::Duration::from_secs(3));
    drop(stream);
    let data = buf.lock().unwrap().clone();
    let n = 8192.min(data.len() / ch);
    let bands = [(0.0, 3000.0), (3000.0, 6000.0), (6000.0, 9000.0), (9000.0, 15000.0), (15000.0, 24000.0)];
    for c in 0..ch {
        let x: Vec<f64> = (0..n).map(|i| data[(data.len() / ch - n + i) * ch + c] as f64).collect();
        let rms = (x.iter().map(|v| v * v).sum::<f64>() / n as f64).sqrt();
        let mut e = vec![0.0; bands.len()];
        let mut peaks: Vec<(f64, f64)> = Vec::new();
        for k in 1..n / 2 {
            let f = k as f64 * rate / n as f64;
            let (mut re, mut im) = (0.0, 0.0);
            for (i, v) in x.iter().enumerate() {
                let a = -2.0 * std::f64::consts::PI * (k * i) as f64 / n as f64;
                re += v * a.cos(); im += v * a.sin();
            }
            peaks.push((re * re + im * im, f));
            if let Some(j) = bands.iter().position(|(lo, hi)| f >= *lo && f < *hi) { e[j] += re * re + im * im; }
        }
        let _ = &peaks;
        let tot: f64 = e.iter().sum::<f64>().max(1e-30);
        print!("ch{c}: rms={rms:.5} ");
        for (j, (lo, hi)) in bands.iter().enumerate() { print!(" {:.0}-{:.0}k:{:4.1}%", lo / 1000.0, hi / 1000.0, 100.0 * e[j] / tot); }
        println!();
        peaks.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        print!("    強い成分(Hz):");
        for (_, f) in peaks.iter().take(8) { print!(" {:.0}", f); }
        println!();
    }
    // 20 msごとのRMS（ch0）。IFが途切れていれば極端に小さいブロックが出る。
    let blk = (rate * 0.02) as usize;
    let frames = data.len() / ch;
    let rms: Vec<f64> = (0..frames / blk).map(|b| {
        ((0..blk).map(|i| { let v = data[(b * blk + i) * ch] as f64; v * v }).sum::<f64>() / blk as f64).sqrt()
    }).collect();
    let max = rms.iter().cloned().fold(0.0, f64::max);
    println!("20msブロック数={} 最大={:.5} 最小={:.5} 最大の1/10未満のブロック={}",
        rms.len(), max, rms.iter().cloned().fold(f64::MAX, f64::min),
        rms.iter().filter(|&&r| r < max / 10.0).count());
    let line: String = rms.iter().map(|&r| {
        let l = (r / max.max(1e-30) * 9.0).round() as u32; char::from_digit(l.min(9), 10).unwrap()
    }).collect();
    println!("{line}");
    // ちょうど0.0のサンプルの連続（ch0）の長さを集計する
    let mut runs: Vec<usize> = Vec::new();
    let mut cur = 0;
    for i in 0..frames {
        if data[i * ch] == 0.0 { cur += 1; } else if cur > 0 { runs.push(cur); cur = 0; }
    }
    if cur > 0 { runs.push(cur); }
    let zeros: usize = runs.iter().sum();
    let mut sorted = runs.clone(); sorted.sort();
    println!("ちょうど0のサンプル={}/{} ({:.1}%) 連続区間数={} 最短={:?} 中央={:?} 最長={:?}",
        zeros, frames, 100.0 * zeros as f64 / frames as f64, runs.len(),
        sorted.first(), sorted.get(sorted.len() / 2), sorted.last());
    let small = data.iter().step_by(ch).filter(|v| v.abs() > 0.0 && v.abs() < 1.0 / 32768.0 * 1.5).count();
    println!("±1LSB程度のサンプル={}", small);
    println!("受信サンプル数={}（期待 約{}）", frames, (rate * 3.0) as usize);
    Ok(())
}
