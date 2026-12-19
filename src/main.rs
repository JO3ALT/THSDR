use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::thread;
use std::sync::mpsc::{channel, Sender, Receiver, RecvTimeoutError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::io::{self,BufRead};

// プロセス間通信用のクレート
use interprocess::local_socket::{LocalSocketListener, LocalSocketStream};
use std::io::Write;

mod constants;
use constants::CHUNK_SIZE;

mod firfilter;
use firfilter::{create_filter, FilterType};

mod agc;
use agc::{create_agc, AGCType};

mod bfo;
use bfo::create_bfo;

// キーボードからの入力コマンドを表すEnum
enum UiCommand {
    AM(i32),
    USB(i32),
    LSB(i32),
    AMUSB(i32),
    AMLSB(i32),
    AGC(i32),
    AF(i32),
    RSSI(String),
    IFOUT(String),
    BFO(f32),
    EXIT,
}

enum InternalCommand {
    AM(FilterType),
    USB(FilterType),
    LSB(FilterType),
    AMUSB(FilterType),
    AMLSB(FilterType),
    AGC(AGCType),
    None,
    AF(FilterType),
    RSSI(String),
    IFOUT(String),
    BFO(f32),
    EXIT,
}

impl UiCommand {
    // 文字列からCommandを生成する関数
    fn from_str(input: &str) -> Option<UiCommand> {
        let parts: Vec<&str> = input.split_whitespace().collect();
        match parts.as_slice() {
            ["AM", param] => param.parse().ok().map(UiCommand::AM),
            ["USB", param] => param.parse().ok().map(UiCommand::USB),
            ["LSB", param] => param.parse().ok().map(UiCommand::LSB),
            ["AMUSB", param] => param.parse().ok().map(UiCommand::AMUSB),
            ["AMLSB", param] => param.parse().ok().map(UiCommand::AMLSB),
            ["AGC", param] => param.parse().ok().map(UiCommand::AGC),
            ["AF", param] => param.parse().ok().map(UiCommand::AF),
            ["RSSI", param] => param.parse().ok().map(UiCommand::RSSI),
            ["IFOUT", param] => param.parse().ok().map(UiCommand::IFOUT),
            ["BFO",param] => param.parse().ok().map(UiCommand::BFO),
            ["EXIT"] => Some(UiCommand::EXIT),
            _ => None,
        }
    }
}


fn main() -> Result<(), anyhow::Error> {

    let host = cpal::default_host();

    // チャンネルを作成してキー入力の結果を送信する
    let (tx, rx): (Sender<InternalCommand>,Receiver<InternalCommand>) = channel();

    // IFデータ用のチャンネル
    let( if_tx, if_rx ): (Sender<[f32; CHUNK_SIZE]>,Receiver<[f32; CHUNK_SIZE]>) = channel();

    // 復調後データ用のチャンネル
    let( audio_tx, audio_rx ): (Sender<[f32; CHUNK_SIZE]>,Receiver<[f32; CHUNK_SIZE]>) = channel();

    // 起動引数：--list-devices / --input 名前の一部 / --output 名前の一部
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--list-devices") {
        list_devices(&host);
        return Ok(());
    }
    let arg_value = |key: &str| {
        args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned()
    };

    // 入力側デバイスのオープンと入力ストリームの起動
    // 既定ではTH-D75のUSB音声を探し、見つからなければシステム既定の入力を使う。
    // WindowsではTH-D75の音声入力は「マイク (ADC1.0)」という名前になる。
    let input_name = arg_value("--input");
    let output_name = arg_value("--output");
    let input_failed = Arc::new(AtomicBool::new(false));
    let output_failed = Arc::new(AtomicBool::new(false));
    let audio_rx = Arc::new(Mutex::new(audio_rx));
    let mut input_stream = Some(open_input(&host, input_name.as_deref(), true, if_tx.clone(), input_failed.clone())?);

    // 出力用デバイスのオープンと出力ストリームの起動
    let mut output_stream = Some(open_output(&host, output_name.as_deref(), audio_rx.clone(), output_failed.clone())?);

    // UI用スレッドの生成
    // 端末UIなど別プロセスからのコマンド受付（/tmp/thsdr_cmd）
    start_command_socket_thread(tx.clone());

    let key_input_thread = start_key_input_thread(tx);

    // データ処理用スレッド
    // (tx,rx) チャンネルは、処理の種類を決定するコマンド
    let process_thread = thread::spawn(move || process_thread(if_rx, audio_tx, rx));

    // EXITコマンド（キーボードまたはパイプ）で処理スレッドが終わったら終了する。
    // GUIから標準入力なしで起動された場合はキー入力スレッドがすぐ終わるので待たない。
    let _ = key_input_thread;

    // 音声デバイスを見張る。無線機のUSB音声は、シリアルポートを閉じたときなどに一時的に
    // 消えることがある。エラーが出たらストリームを閉じ、デバイスが戻るまで開き直す。
    while !process_thread.is_finished() {
        thread::sleep(Duration::from_millis(500));
        if input_failed.load(Ordering::SeqCst) {
            input_stream = None;
            // 開き直すときは既定の入力に逃げず、無線機の音声デバイスが戻るのを待つ
            match open_input(&host, input_name.as_deref(), false, if_tx.clone(), input_failed.clone()) {
                Ok(s) => {
                    input_failed.store(false, Ordering::SeqCst);
                    input_stream = Some(s);
                }
                Err(e) => eprintln!("入力デバイスを開き直せません（再試行します）: {}", e),
            }
        }
        if output_failed.load(Ordering::SeqCst) {
            output_stream = None;
            // 出力は既定のデバイスに開き直す
            match open_output(&host, None, audio_rx.clone(), output_failed.clone()) {
                Ok(s) => {
                    output_failed.store(false, Ordering::SeqCst);
                    output_stream = Some(s);
                }
                Err(e) => eprintln!("出力デバイスを開き直せません（再試行します）: {}", e),
            }
        }
    }
    drop((input_stream, output_stream));
    process_thread.join().unwrap();

    Ok(())
}

/// 入力デバイスを探してストリームを開始する。エラーが起きたら failed を立てる。
/// use_default が真なら、無線機の音声が見つからないときシステム既定の入力を使う。
fn open_input(
    host: &cpal::Host,
    name: Option<&str>,
    use_default: bool,
    if_tx: Sender<[f32; CHUNK_SIZE]>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, anyhow::Error> {
    let device = match name {
        Some(name) => find_device(host.input_devices()?, name)
            .ok_or_else(|| anyhow::anyhow!("入力デバイス \"{}\" が見つかりません（--list-devices で確認）", name))?,
        None => find_device(host.input_devices()?, "TH-D75")
            .or_else(|| host.input_devices().ok().and_then(|d| find_device(d, "ADC1.0")))
            .or_else(|| if use_default { host.default_input_device() } else { None })
            .ok_or_else(|| anyhow::anyhow!("入力デバイスがありません"))?,
    };
    println!("入力デバイス: {}", device.name().unwrap_or_default());
    let stream = create_input_stream(&device, if_tx, failed)?;
    stream.play()?;
    Ok(stream)
}

/// 出力デバイス（指定がなければ既定）を開いてストリームを開始する
fn open_output(
    host: &cpal::Host,
    name: Option<&str>,
    audio_rx: Arc<Mutex<Receiver<[f32; CHUNK_SIZE]>>>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, anyhow::Error> {
    let device = match name {
        Some(name) => find_device(host.output_devices()?, name)
            .ok_or_else(|| anyhow::anyhow!("出力デバイス \"{}\" が見つかりません（--list-devices で確認）", name))?,
        None => host.default_output_device()
            .ok_or_else(|| anyhow::anyhow!("出力デバイスがありません"))?,
    };
    println!("出力デバイス: {}", device.name().unwrap_or_default());
    let stream = create_output_stream(&device, audio_rx, failed)?;
    stream.play()?;
    Ok(stream)
}

// 名前に指定文字列を含む最初のデバイスを返す（大文字小文字を区別しない）
fn find_device<I: Iterator<Item = cpal::Device>>(devices: I, name: &str) -> Option<cpal::Device> {
    let key = name.to_lowercase();
    devices.into_iter().find(|d| d.name().map(|n| n.to_lowercase().contains(&key)).unwrap_or(false))
}

fn list_devices(host: &cpal::Host) {
    println!("入力デバイス:");
    if let Ok(devices) = host.input_devices() {
        for d in devices {
            println!("  {}", d.name().unwrap_or_default());
        }
    }
    println!("出力デバイス:");
    if let Ok(devices) = host.output_devices() {
        for d in devices {
            println!("  {}", d.name().unwrap_or_default());
        }
    }
}

// コマンド文字列1行を処理する。終了コマンドまたは送信失敗のときfalseを返す。
fn handle_command_line(line: &str, tx: &Sender<InternalCommand>) -> bool {
    let internalcomm = match UiCommand::from_str(line) {
        Some(command) => {
            // コマンドのデコード
            println!("OK");
            command_decode( command )
        }
        None => {
            InternalCommand::None
        }
    };

    if let InternalCommand::None = internalcomm {
        println!("Invalid command");
        return true;
    }
    let finished = matches!(internalcomm, InternalCommand::EXIT);
    // 処理スレッドにコマンドを送信する。
    if tx.send( internalcomm ).is_err() {
        eprintln!("Error sending key input result to output thread");
        return false;
    }
    if finished {
        println!("Program finished.");
        return false; // プログラムを終了する
    }
    true
}

fn start_key_input_thread(tx: Sender<InternalCommand>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let stdin = io::stdin();
        let handle = stdin.lock();
        for line in handle.lines() {
            let Ok(line) = line else { break };  // 標準入力がない（GUIから起動）ときは終える
            if !handle_command_line(&line, &tx) {
                break;
            }
        }
    })
}

// 名前付きパイプ /tmp/thsdr_cmd でコマンドを受け付ける。
// 1行1コマンドで、キーボード入力と同じ書式を使う（例: "AM 6"）。
pub const COMMAND_SOCKET: &str = "/tmp/thsdr_cmd";

fn start_command_socket_thread(tx: Sender<InternalCommand>) {
    #[cfg(unix)]
    let _ = std::fs::remove_file(COMMAND_SOCKET); // 前回の残りを削除
    let listener = match LocalSocketListener::bind(COMMAND_SOCKET) {
        Ok(listener) => listener,
        Err(e) => {
            println!("コマンド用名前付きパイプを作成できません: {}", e);
            return;
        }
    };
    thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(connection) = connection else { continue };
            let tx = tx.clone();
            thread::spawn(move || {
                for line in io::BufReader::new(connection).lines() {
                    let Ok(line) = line else { break };
                    if !handle_command_line(line.trim(), &tx) {
                        break;
                    }
                }
            });
        }
    });
}

fn create_input_stream(
    device: &cpal::Device,
    if_tx: Sender<[f32; CHUNK_SIZE]>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, anyhow::Error> {
    let config: cpal::StreamConfig = device.default_input_config()?.into();

    #[cfg(debug_assertions)]
    println!( "Input channels = {}", config.channels );

    let mut if_data: [f32; CHUNK_SIZE] = [0.0; CHUNK_SIZE];
    let mut count = 0;

    let input_stream = device.build_input_stream(
        &config,
        move |data: &[f32], _: &cpal::InputCallbackInfo| {

            for i in (0..data.len()).step_by(config.channels as usize) {   // 1チャンネルの信号のみを取り出す
                if_data[count] = data[i];

                count += 1;
                if count >= CHUNK_SIZE {
                    let _ = if_tx.send( if_data ).is_err();
                    count = 0;
                }
            }
        },
        move |err| {
            eprintln!("Input error: {:?}", err);
            failed.store(true, Ordering::SeqCst);
        },
    )?;
    Ok(input_stream)
}

fn create_output_stream(
    device: &cpal::Device,
    audio_rx: Arc<Mutex<Receiver<[f32; CHUNK_SIZE]>>>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, anyhow::Error> {
    let config: cpal::StreamConfig = device.default_output_config()?.into();
    let mut ring_buffer = RingBuffer::new();

    let output_stream = device.build_output_stream(
        &config,
        move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {

            // チャンクのサイズとオーディオデータのサイズを合わせる必要がある。
            // 入力が途切れている間は無音で埋める（コールバックを長く止めない）
            let rx = audio_rx.lock().unwrap();
            while ring_buffer.available_data()*(config.channels as usize) < data.len() {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(audio_data) => ring_buffer.push_slice( &audio_data ),
                    Err(_) => ring_buffer.push_slice( &[0.0; CHUNK_SIZE] ),
                }
            }

            for i in (0..data.len()).step_by(config.channels as usize) {
                let d=ring_buffer.pop().unwrap();
                for j in 0..config.channels as usize {
                    data[i+j]= d;
                }
            }
        },
        move |err| {
            eprintln!("Output error: {:?}", err);
            failed.store(true, Ordering::SeqCst);
        },
    )?;
    Ok(output_stream)
}

// データ処理スレッド
fn process_thread( if_rx: Receiver<[f32; CHUNK_SIZE]>, audio_tx: Sender<[f32; CHUNK_SIZE]>, rx: Receiver<InternalCommand> ) {
    let mut if_filter = create_filter(FilterType::AM11K);
    let mut agc = create_agc(AGCType::AGC05);
    let mut af_filter = create_filter(FilterType::AF11K);
    let mut rssi_path: String = "".to_string();
    let mut receive_data_path: String = "".to_string();
    let mut bfo_freq:f32 = 0.0;
    let mut bfo = create_bfo();

    // 受信したデータに対する処理を行う
    loop {
        let command = rx.try_recv().unwrap_or(InternalCommand::None); // キー入力結果を受信
        match command {
            InternalCommand::AM(FilterType::AM3K) => if_filter = create_filter(FilterType::AM3K),
            InternalCommand::AM(FilterType::AM6K) => if_filter = create_filter(FilterType::AM6K),
            InternalCommand::AM(FilterType::AM11K) => if_filter = create_filter(FilterType::AM11K),
            InternalCommand::AM(FilterType::None) => if_filter = create_filter(FilterType::None),
            InternalCommand::AM(_) => if_filter = create_filter(FilterType::None),
            InternalCommand::AGC(AGCType::AGC05) => agc = create_agc(AGCType::AGC05),
            InternalCommand::AGC(AGCType::AGC15) => agc = create_agc(AGCType::AGC15),
            InternalCommand::AGC(AGCType::AGC20) => agc = create_agc(AGCType::AGC20),
            InternalCommand::AGC(AGCType::AGC30) => agc = create_agc(AGCType::AGC30),
            InternalCommand::AGC(AGCType::AGC50) => agc = create_agc(AGCType::AGC50),
            InternalCommand::AGC(AGCType::None) => agc = create_agc(AGCType::None),
            InternalCommand::AF(FilterType::AF3K) => af_filter = create_filter(FilterType::AF3K),
            InternalCommand::AF(FilterType::AF6K) => af_filter = create_filter(FilterType::AF6K),
            InternalCommand::AF(FilterType::AF11K) => af_filter = create_filter(FilterType::AF11K),
            InternalCommand::AF(_) => af_filter = create_filter(FilterType::None),
            InternalCommand::USB(FilterType::USB3K) => if_filter = create_filter(FilterType::USB3K),
            InternalCommand::USB(FilterType::USB2K) => if_filter = create_filter(FilterType::USB2K),
            InternalCommand::USB(_) => if_filter = create_filter(FilterType::None),
            InternalCommand::LSB(FilterType::LSB3K) => if_filter = create_filter(FilterType::LSB3K),
            InternalCommand::LSB(FilterType::LSB2K) => if_filter = create_filter(FilterType::LSB2K),
            InternalCommand::LSB(_) => if_filter = create_filter(FilterType::None),
            InternalCommand::AMUSB(FilterType::AMUSB3K) => if_filter = create_filter(FilterType::AMUSB3K),
            InternalCommand::AMUSB(FilterType::AMUSB6K) => if_filter = create_filter(FilterType::AMUSB6K),
            InternalCommand::AMUSB(FilterType::AMUSB7K) => if_filter = create_filter(FilterType::AMUSB7K),
            InternalCommand::AMUSB(_) => if_filter = create_filter(FilterType::None),
            InternalCommand::AMLSB(FilterType::AMLSB3K) => if_filter = create_filter(FilterType::AMLSB3K),
            InternalCommand::AMLSB(FilterType::AMLSB6K) => if_filter = create_filter(FilterType::AMLSB6K),
            InternalCommand::AMLSB(FilterType::AMLSB7K) => if_filter = create_filter(FilterType::AMLSB7K),
            InternalCommand::AMLSB(_) => if_filter = create_filter(FilterType::None),
            InternalCommand::RSSI(rssi_name) => {
                if rssi_name != "None" {
                    rssi_path = format!("/tmp/{}", rssi_name);    // /tmpの下に名前付きパイプを作る。
                }
                else {
                    rssi_path = "".to_string();
                }
            },
            InternalCommand::IFOUT(ifout_name) => {
                if ifout_name != "None" {
                    receive_data_path = format!("/tmp/{}", ifout_name);    // /tmpの下に名前付きパイプを作る。
                }
                else {
                    receive_data_path = "".to_string();
                }
            },
            InternalCommand::BFO(freq) => {
                bfo_freq = freq;
            },
            InternalCommand::None => {},
            InternalCommand::EXIT => { break; },
        };

        // データ待ち
        // 入力デバイスを開き直している間はデータが来ないので、待ち切ったらコマンドの確認に戻る
        let if_data: [f32; CHUNK_SIZE] = match if_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(d) => d,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };


        // 中間周波数のデータを名前付きパイプに出力する。
        // 帯域の状態を表示することを想定している。
        if !receive_data_output( &if_data, &receive_data_path ) { receive_data_path = "".to_string(); };

        // IFフィルタ
        let filtered = if_filter(&if_data);

        // AGC
        let (mut agc_data, rssi) = agc(&filtered);

        // RSSI表示  表示に失敗したらfalseが返る。
        // GUIの受け口が一時的にふさがっていることがあるので、失敗しても送信はやめない
        let _ = rssi_output( rssi, &rssi_path );

        if bfo_freq != 0.0 {
            let bfo_signal=bfo( bfo_freq );
            for i in 0..CHUNK_SIZE {
                agc_data[i] = agc_data[i] + bfo_signal[i];
            }
        }
        // 検波
        let det = agc_data.map( |x| (x.abs()-0.5)*2.0 );

        // AF出力用フィルタ
        let filtered_audio = af_filter( &det );

        // データの送信
        let _ = audio_tx.send( filtered_audio );
    }
}

fn command_decode( comm: UiCommand ) -> InternalCommand {

    match comm {
        UiCommand::AM(param) => {
            InternalCommand::AM(
                match param {
                    i32::MIN..=4 => FilterType::AM3K,
                    5..=8 => FilterType::AM6K,
                    9..=13 => FilterType::AM11K,
                    14..=i32::MAX => FilterType::None,
                })
        },
        UiCommand::USB(param) => {
            InternalCommand::USB(
                match param {
                    i32::MIN..=2 => FilterType::USB2K,
                    3..=4 => FilterType::USB3K,
                    5..=i32::MAX => FilterType::None,
                })
        },
        UiCommand::LSB(param) => {
            InternalCommand::LSB(
                match param {
                    i32::MIN..=2 => FilterType::LSB2K,
                    3..=4 => FilterType::LSB3K,
                    5..=i32::MAX => FilterType::None,
                })
        },
        UiCommand::AMUSB(param) => {
            InternalCommand::AMUSB(
                match param {
                    i32::MIN..=4 => FilterType::AMUSB3K,
                    5..=6 => FilterType::AMUSB6K,
                    7..=8 => FilterType::AMUSB7K,
                    9..=i32::MAX => FilterType::None,
                })
        },
        UiCommand::AMLSB(param) => {
            InternalCommand::AMLSB(
                match param {
                    i32::MIN..=4 => FilterType::AMLSB3K,
                    5..=6 => FilterType::AMLSB6K,
                    7..=8 => FilterType::AMLSB7K,
                    9..=i32::MAX => FilterType::None,
                })
        },
        UiCommand::AGC(param) => {
            InternalCommand::AGC(
                match param {
                    i32::MIN..=-1 => AGCType::None,
                    0 => AGCType::AGC05,
                    1 => AGCType::AGC15,
                    2 => AGCType::AGC20,
                    3 => AGCType::AGC30,
                    4..=i32::MAX => AGCType::AGC50,
                })
        },
        UiCommand::AF(param) => {
            InternalCommand::AF(
                match param {
                    i32::MIN..=4 => FilterType::AF3K,
                    5..=8 => FilterType::AF6K,
                    9..=i32::MAX => FilterType::AF11K,
                })
        },
        UiCommand::RSSI(param) => {
            InternalCommand::RSSI(param)
        },
        UiCommand::IFOUT(param) => {
            InternalCommand::IFOUT(param)
        },
        UiCommand::BFO(param) => {
            InternalCommand::BFO(param)
        },
        UiCommand::EXIT => {
            InternalCommand::EXIT
        },
    }
}

struct RingBuffer {
    buffer: [f32; 2*CHUNK_SIZE],
    head: usize, // 最新のデータが格納されているインデックス
    tail: usize, // 次に古いデータを上書きするインデックス
    size: usize,
}

impl RingBuffer {
    fn new() -> Self {
        RingBuffer {
            buffer: [0.0; 2*CHUNK_SIZE],
            head: 0,
            tail: 0,
            size: 0,
        }
    }

    fn push_slice(&mut self, values: &[f32]) {
        for &value in values {
            self.buffer[self.tail] = value;
            self.tail = (self.tail + 1) % self.buffer.len();
        }
        self.size += values.len();
    }

    fn pop(&mut self) -> Option<f32> {
        if self.size != 0 {
            let value = self.buffer[self.head];
            self.head = (self.head + 1) % self.buffer.len();
            self.size -= 1;
            Some(value)
        } else {
            None
        }
    }

    fn available_data(&self) -> usize {
        self.size
    }
}

// RSSI データを名前付きパイプに出力する関数
fn rssi_output( rssi: f32, rssi_path: &str ) -> bool {

    let path = rssi_path;

    if path != "" {
        let rssi_pipe = LocalSocketStream::connect(path);
        // RSSIを名前付きパイプに出力する。
        if let Ok(mut rssi_pipe) = rssi_pipe {
            let bytes = rssi.to_ne_bytes();  // RSSIをバイト列に変換する。
            if let Err(e) = rssi_pipe.write_all(&bytes) {
                let _ = e;  // 毎回出すと出力があふれるので表示しない
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

// 受信データを名前付きパイプに出力する関数
fn receive_data_output( data: &[f32; CHUNK_SIZE], receive_data_path: &str ) -> bool {

    let path = receive_data_path;

    if path != "" {
        let receive_data_pipe = LocalSocketStream::connect(path);
        // 受信データを名前付きパイプに出力する。
        if let Ok(mut receive_data_pipe) = receive_data_pipe {
            // 配列をバイト列Vec<u8>にする。
            let bytes = data.iter().flat_map(|&value| value.to_ne_bytes()).collect::<Vec<u8>>();
            if let Err(e) = receive_data_pipe.write_all(&bytes) {
                println!("受信データ用名前付きパイプへの書き込みに失敗しました: {}", e);
                return false;
            }
        } else {
            println!("受信データ用名前付きパイプに出力できません。");
            return false;
        }
    }
    true
}
