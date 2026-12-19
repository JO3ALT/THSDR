unit mainform;

{ THSDR GUI（Lazarus版）
  端末UI（examples/radio_ui）と同じ機能を持つGUI。

  連携先（READMEの「全体の起動手順」を参照）
    無線機（シリアル）  周波数の設定・問い合わせ（radio.pas）
    /tmp/thsdr_cmd   GUI → thsdr          信号処理コマンド（例: "AM 6"）
    /tmp/rssi        thsdr → GUI          RSSI（f32）
    /tmp/thsdr_freq  GUI → スペクトラム表示 設定周波数（Hz、10進1行） }

{$mode objfpc}{$H+}

interface

uses
  Classes, SysUtils, Math, Forms, Controls, Graphics, Dialogs, StdCtrls, ExtCtrls,
  ComCtrls, Process, serial, radio, ipc, thsdrproc;

type

  { TMainFrm }

  TMainFrm = class(TForm)
    { 接続 }
    ConnectionGroup: TGroupBox;
    PortLabel: TLabel;
    PortCombo: TComboBox;
    InitCheck: TCheckBox;
    RssiCheck: TCheckBox;
    ConnectButton: TButton;
    { 周波数 }
    FrequencyGroup: TGroupBox;
    FreqDisplay: TLabel;
    FreqInputLabel: TLabel;
    FreqEdit: TEdit;
    SetButton: TButton;
    StepLabel: TLabel;
    StepCombo: TComboBox;
    UpButton: TButton;
    DownButton: TButton;
    RefreshButton: TButton;
    { RSSI }
    RssiGroup: TGroupBox;
    SMeter: TPaintBox;
    RssiValue: TLabel;
    { 信号処理（thsdr） }
    DemodGroup: TGroupBox;
    ModeLabel: TLabel;
    ModeCombo: TComboBox;
    WidthLabel: TLabel;
    WidthCombo: TComboBox;
    IfOutButton: TButton;
    DemodStatus: TLabel;
    { 状態 }
    StatusBar: TStatusBar;
    PollTimer: TTimer;
    procedure FormCreate(Sender: TObject);
    procedure FormDestroy(Sender: TObject);
    procedure ConnectButtonClick(Sender: TObject);
    procedure PortComboDropDown(Sender: TObject);
    procedure SetButtonClick(Sender: TObject);
    procedure FreqEditKeyPress(Sender: TObject; var Key: Char);
    procedure UpButtonClick(Sender: TObject);
    procedure StepComboChange(Sender: TObject);
    procedure DownButtonClick(Sender: TObject);
    procedure RefreshButtonClick(Sender: TObject);
    procedure ModeComboChange(Sender: TObject);
    procedure WidthComboChange(Sender: TObject);
    procedure SMeterPaint(Sender: TObject);
    procedure IfOutButtonClick(Sender: TObject);
    procedure PollTimerTimer(Sender: TObject);
  private
    FConnected: Boolean;
    FBusy: Boolean;
    FFocusBefore: TWinControl;     // 応答待ちで部品を無効にする前にフォーカスがあった部品
    FPort: TSerialHandle;
    FFreqs: array[0..1] of Int64;  // バンドごとの読み戻し周波数（-1は不明）
    FRssiListener: TPipeListener;
    FRssi: Single;
    FRssiAt: QWord;                // RSSIを受けた時刻（0は未受信）
    FRssiAskAt: QWord;             // 最後にRSSIの送信を頼んだ時刻
    FMeterDb: Double;              // Sメーターの表示値（S9からのdB、NaNは表示なし）
    FSpectrumSent: Int64;          // スペクトラム表示へ送った周波数（-1は未送信）
    FThsdr: TThsdrProcess;         // GUIが起動した信号処理部
    FThsdrSyncAt: QWord;           // この時刻を過ぎたら初期設定を送る（0は送信済み）
    FThsdrLost: Boolean;           // 終了を報告済み
    FSpectrum: TProcess;           // GUIが起動したスペクトラム表示（nilや終了済みのこともある）
    FIfOutAt: QWord;               // この時刻を過ぎたらIFOUTを送る（0は送信予定なし）
    function SpectrumRunning: Boolean;
    procedure SearchPort;
    procedure StartSpectrum;
    procedure StopSpectrum;
    procedure StartThsdr;
    procedure PollThsdr;
    procedure FillWidths;
    function DemodCommand: string;
    function Band: Integer;
    function ConnectRadio(out Err: string): Boolean;
    procedure StartupCheck(Data: PtrInt);
    procedure SetStatus(const Msg: string);
    procedure UpdateControls;
    procedure UpdateFrequency;
    procedure Request(SetHz: Int64);
    procedure Tune(Direction: Integer);
    procedure ShowStep(StepHz: Int64);
    procedure ApplyRadioMode;
    procedure SyncModeOnConnect;
    procedure SendToThsdr(const Command: string);
    procedure Disconnect;
    { 無線機・パイプからの通知（メインスレッド） }
    procedure RadioFrequency(ABand: Integer; Hz, StepHz: Int64);
    procedure RadioStatus(const Msg: string);
    procedure RadioDone(Sender: TObject);
    procedure RssiData(const Data: TBytes);
    procedure RssiError(const Msg: string);
  public
  end;

const
  { ステップ（Hz）。StepComboの並びと同じ。先頭の4つはFINEモードのステップ
    （AM/LSB/USB/CWのときだけ使える）、残りはTH-D75のSFの番号順。 }
  Steps: array[0..15] of Int64 = (20, 100, 500, 1000, 5000, 6250, 8333, 9000, 10000,
    12500, 15000, 20000, 25000, 30000, 50000, 100000);

  { GUIのモード（ModeComboの順）に対応する無線機のモード（MD）。
    AM(USB)・AM(LSB)はthsdr側の復調方式なので、無線機はAMにする。 }
  RadioModes: array[0..4] of Integer = (2, 4, 3, 2, 2);

  { 復調モード：thsdrのコマンド名。ModeComboの並びと同じ順。 }
  ModeCommands: array[0..4] of string = ('AM', 'USB', 'LSB', 'AMUSB', 'AMLSB');

  { Sメーターの校正：RSSI（復調前の平均振幅）が何dBFSのときS9とするか。
    1 S単位は6 dB。S0はS9の54 dB下、目盛りの右端はS9+60 dB。 }
  S9Dbfs = -60.0;
  DbPerS = 6.0;

var
  MainFrm: TMainFrm;

implementation

{$R *.lfm}

{ 各モードで選べる帯域（kHz）。0は帯域制限なし（wide）。
  examples/radio_ui/dsp.rs と同じ内容。 }
function WidthsOf(Mode: Integer): TStringArray;
begin
  case Mode of
    0: Result := ['3', '6', '11', '0'];
    1, 2: Result := ['2', '3', '0'];
  else
    Result := ['3', '6', '7', '0'];
  end;
end;

{ TMainFrm }

procedure TMainFrm.FormCreate(Sender: TObject);
begin
  FFreqs[0] := -1;
  FFreqs[1] := -1;
  FSpectrumSent := -1;
  FMeterDb := NaN;
  StepCombo.ItemIndex := 4;  // 5 kHz（接続後は無線機のステップに合わせる）
  ModeCombo.ItemIndex := 0;  // AM
  FillWidths;
  WidthCombo.ItemIndex := 2; // 11 kHz（thsdrの起動時設定）
  DemodStatus.Caption := '未送信（モード・帯域を変えるとすぐ送信）';
  UpdateControls;
  UpdateFrequency;
  SearchPort;
  // フォームが表示されてから無線機に接続し、状態を確かめる
  Application.QueueAsyncCall(@StartupCheck, 0);
  // スペクトラム表示は「IF表示開始」ボタンで起動する
  StartThsdr;
end;

procedure TMainFrm.FormDestroy(Sender: TObject);
begin
  Disconnect;
  FreeAndNil(FThsdr);  // EXITを送って終了させる
  StopSpectrum;
end;

{ シリアルポートを列挙し、TH-D75のポートを接続先の既定にする（ポートは開かない） }
procedure TMainFrm.SearchPort;
var
  Found: string;
begin
  ListSerialPorts(PortCombo.Items);
  Found := FindRadioPort(PortCombo.Items);
  if Found <> '' then
  begin
    PortCombo.Text := Found;
    SetStatus('TH-D75 を ' + Found + ' で見つけました');
  end
  else
  begin
    PortCombo.Text := '';  // 起動時の確認で「見つからない」として扱う
    SetStatus('TH-D75 が見つかりません（電源・USBケーブルを確認）');
  end;
end;

{ スペクトラム・ウォーターフォール表示を別ウィンドウで起動する }
function TMainFrm.SpectrumRunning: Boolean;
begin
  Result := Assigned(FSpectrum) and FSpectrum.Running;
end;

procedure TMainFrm.StartSpectrum;
var
  Exe: string;
begin
  if SpectrumRunning then
    Exit;
  // 利用者が閉じた後なら、終了済みのプロセスを片付けてから起動し直す
  FreeAndNil(FSpectrum);
  {$IFDEF WINDOWS}
  Exe := TThsdrProcess.FindTarget('examples\spectrum.exe');
  {$ELSE}
  Exe := TThsdrProcess.FindTarget('examples/spectrum');
  {$ENDIF}
  if Exe = '' then
  begin
    SetStatus('スペクトラム表示が見つかりません（cargo build --release --example spectrum）');
    Exit;
  end;
  FSpectrum := TProcess.Create(nil);
  FSpectrum.Executable := Exe;
  FSpectrum.CurrentDirectory := ExtractFilePath(Exe);
  FSpectrum.Options := [poNoConsole];
  try
    FSpectrum.Execute;
  except
    on E: Exception do
    begin
      SetStatus('スペクトラム表示を起動できません: ' + E.Message);
      FreeAndNil(FSpectrum);
    end;
  end;
end;

procedure TMainFrm.StopSpectrum;
begin
  if Assigned(FSpectrum) then
  begin
    if FSpectrum.Running then
      FSpectrum.Terminate(0);
    FreeAndNil(FSpectrum);
  end;
end;

{ 信号処理部 thsdr を起動する。起動後しばらくして復調設定を送る（PollThsdr）。 }
procedure TMainFrm.StartThsdr;
var
  Exe, Err: string;
begin
  if not Assigned(FThsdr) then
    FThsdr := TThsdrProcess.Create;
  if FThsdr.Running then
    Exit;
  Exe := TThsdrProcess.FindExe;
  if Exe = '' then
  begin
    DemodStatus.Caption := 'thsdrの実行ファイルが見つかりません（cargo build --release）';
    Exit;
  end;
  if not FThsdr.Start(Exe, [], Err) then
  begin
    DemodStatus.Caption := 'thsdrを起動できません: ' + Err;
    Exit;
  end;
  FThsdrLost := False;
  FThsdrSyncAt := GetTickCount64 + 1000;
  DemodStatus.Caption := 'thsdrを起動しました';
end;

{ thsdrの出力を読み、状態欄に出す。初期設定の送信と、終了の検出も行う。 }
procedure TMainFrm.PollThsdr;
var
  Lines: TStringList;
  L: string;
begin
  // IF表示開始ボタンで起動したスペクトラム表示が待ち受けを作ってからIFOUTを送る
  if (FIfOutAt > 0) and (GetTickCount64 >= FIfOutAt) then
  begin
    FIfOutAt := 0;
    if SpectrumRunning then
      SendToThsdr('IFOUT ifout');
  end;
  if not Assigned(FThsdr) then
    Exit;
  Lines := TStringList.Create;
  try
    FThsdr.ReadLines(Lines);
    for L in Lines do
      if (L <> 'OK') then
        SetStatus('thsdr: ' + L);
  finally
    Lines.Free;
  end;
  if FThsdr.Running then
  begin
    if (FThsdrSyncAt > 0) and (GetTickCount64 >= FThsdrSyncAt) then
    begin
      FThsdrSyncAt := 0;
      SendToThsdr(DemodCommand);
      if SpectrumRunning then
        FThsdr.SendLine('IFOUT ifout');  // スペクトラム表示へIFを送り始める
      if FConnected and RssiCheck.Checked then
        SendToThsdr('RSSI rssi');
    end;
  end
  else if not FThsdrLost then
  begin
    FThsdrLost := True;
    DemodStatus.Caption := Format('thsdrが終了しました（終了コード %d）', [FThsdr.ExitCode]);
  end;
end;

{ SDR（IF出力）はBバンドでしか使えないので、常にBバンドを操作する }
function TMainFrm.Band: Integer;
begin
  Result := 1;
end;

procedure TMainFrm.SetStatus(const Msg: string);
begin
  StatusBar.SimpleText := Msg;
end;

{ 接続状態と処理中かどうかに応じて、操作できる部品を切り替える }
procedure TMainFrm.UpdateControls;
var
  Ready: Boolean;
begin
  Ready := FConnected and not FBusy;
  SetButton.Enabled := Ready;
  UpButton.Enabled := Ready;
  DownButton.Enabled := Ready;
  RefreshButton.Enabled := Ready;
  StepCombo.Enabled := not FBusy;  // 応答待ちの間は無線機へ設定しに行けない
  ConnectButton.Enabled := not FBusy;
  if FConnected then
    ConnectButton.Caption := '切断'
  else
    ConnectButton.Caption := '接続';
  PortCombo.Enabled := not FConnected;
  InitCheck.Enabled := not FConnected;
  RssiCheck.Enabled := not FConnected;
end;

procedure TMainFrm.UpdateFrequency;
begin
  if FFreqs[Band] >= 0 then
    FreqDisplay.Caption := Format('%.6f MHz', [FFreqs[Band] / 1e6])
  else
    FreqDisplay.Caption := '---.------ MHz';
end;

procedure TMainFrm.ConnectButtonClick(Sender: TObject);
var
  Err: string;
begin
  if FConnected then
  begin
    Disconnect;
    SetStatus('切断しました');
    Exit;
  end;
  if ConnectRadio(Err) then
    SetStatus(PortCombo.Text + ' に接続しました。' + Err)
  else
    SetStatus(Err);
end;

{ 無線機に接続し、SDRが使える状態（Bバンド・IF出力）かを確かめる。
  使えなければ切断して、理由をErrに返す。 }
function TMainFrm.ConnectRadio(out Err: string): Boolean;
var
  Msg: string;
begin
  Result := False;
  Screen.Cursor := crHourGlass;
  try
    if not OpenRadio(PortCombo.Text, InitCheck.Checked, FPort, Err) then
      Exit;
    case QueryOperatingBand(FPort) of
      1: ;
      0:
        begin
          Err := '無線機の操作バンドがAになっています。SDRはBバンドでしか使えません。' +
            '無線機でBバンドを選んでから起動し直してください。';
          CloseRadio(FPort);
          FPort := 0;
          Exit;
        end;
    else
      Err := PortCombo.Text + ' の無線機が応答しません（BC）。電源とUSBケーブルを確認してください。';
      CloseRadio(FPort);
      FPort := 0;
      Exit;
    end;
    // USB音声を12 kHz IF出力にする。シングルバンド表示・メニューNo.102「IF」でないと拒否される。
    if not SetIfOutput(FPort, Msg) then
    begin
      Err := Msg + #13#10'無線機をシングルバンド表示にし、メニューNo.102を「IF」にしてから起動し直してください。';
      CloseRadio(FPort);
      FPort := 0;
      Exit;
    end;
    Err := Msg;
  finally
    Screen.Cursor := crDefault;
  end;
  // RSSIはthsdrが接続してくるので、こちらで待ち受ける
  if RssiCheck.Checked then
  begin
    FRssiListener := TPipeListener.Create(RssiPipe, @RssiData, @RssiError);
    // 待ち受けを作ってからthsdrにRSSIの出力を頼む（起動直後なら初期設定で送る）
    if Assigned(FThsdr) and FThsdr.Running and (FThsdrSyncAt = 0) then
      SendToThsdr('RSSI rssi');
  end;
  FConnected := True;
  FRssiAt := 0;
  SyncModeOnConnect;
  Request(-1);  // Bバンドの周波数を問い合わせる
  Result := True;
end;

function RadioModeName(Mode: Integer): string;
begin
  case Mode of
    0: Result := 'FM';
    1: Result := 'DV';
    2: Result := 'AM';
    3: Result := 'LSB';
    4: Result := 'USB';
    5: Result := 'CW';
  else
    Result := '?';
  end;
end;

{ 起動直後の確認：無線機が見つかり、SDRが使える状態でなければ、理由を出して終了する }
procedure TMainFrm.StartupCheck(Data: PtrInt);
var
  Err: string;
begin
  if PortCombo.Text = '' then
    Err := 'TH-D75 が見つかりません。電源とUSBケーブルを確認してください。'
  else if ConnectRadio(Err) then
  begin
    SetStatus(PortCombo.Text + ' に接続しました。' + Err);
    Exit;
  end;
  MessageDlg('THSDR', Err + #13#10#13#10'終了します。', mtError, [mbOK], 0);
  Close;
end;

{ 一覧を開くたびにポートを列挙し直す（後から挿したUSBケーブルも出るように）。
  問い合わせはしないので速い。 }
procedure TMainFrm.PortComboDropDown(Sender: TObject);
var
  T: string;
begin
  T := PortCombo.Text;
  ListSerialPorts(PortCombo.Items);
  PortCombo.Text := T;
end;

procedure TMainFrm.Disconnect;
begin
  if Assigned(FRssiListener) then
  begin
    if Assigned(FThsdr) and FThsdr.Running then
      FThsdr.SendLine('RSSI None');
    FRssiListener.Shutdown;
    FreeAndNil(FRssiListener);
  end;
  if FConnected then
    CloseRadio(FPort);
  FPort := 0;
  FConnected := False;
  FFreqs[0] := -1;
  FFreqs[1] := -1;
  FSpectrumSent := -1;
  if not (csDestroying in ComponentState) then
  begin
    UpdateFrequency;
    UpdateControls;
  end;
end;

{ 周波数の読み取り（SetHz < 0）または設定と読み戻し }
procedure TMainFrm.Request(SetHz: Int64);
begin
  if not FConnected or FBusy then
    Exit;
  // ボタンを無効にするとフォーカスが周波数入力欄へ移るので、戻す先を覚えておく
  FFocusBefore := ActiveControl;
  FBusy := True;
  UpdateControls;
  SetStatus('無線機の応答を待っています...');
  TRadioRequest.Create(FPort, Band, SetHz, @RadioFrequency, @RadioStatus, @RadioDone);
end;

procedure TMainFrm.RadioFrequency(ABand: Integer; Hz, StepHz: Int64);
begin
  FFreqs[ABand] := Hz;
  // 無線機のステップが変わったら（バンドが変わったときなど）、ステップ欄もそれに合わせる
  if StepHz > 0 then
    ShowStep(StepHz);
  UpdateFrequency;
end;

procedure TMainFrm.RadioStatus(const Msg: string);
begin
  SetStatus(Msg);
end;

procedure TMainFrm.RadioDone(Sender: TObject);
begin
  FBusy := False;
  UpdateControls;
  if Assigned(FFocusBefore) and FFocusBefore.CanFocus then
    FFocusBefore.SetFocus;
  FFocusBefore := nil;
end;

procedure TMainFrm.SetButtonClick(Sender: TObject);
var
  Hz: Int64;
  Err: string;
begin
  if not FConnected or FBusy then
    Exit;
  if not ParseMHz(FreqEdit.Text, Hz, Err) then
  begin
    SetStatus(Err);
    Exit;
  end;
  FreqEdit.Clear;
  Request(Hz);
end;

procedure TMainFrm.FreqEditKeyPress(Sender: TObject; var Key: Char);
begin
  if Key = #13 then
  begin
    SetButtonClick(Sender);
    Key := #0;
  end;
  // 文字の制限はしない（全角や単位付きの入力はParseMHzで解釈する）
end;

{ 最後に読み取った周波数からステップ分だけ上下させる }
procedure TMainFrm.Tune(Direction: Integer);
var
  Hz, Step: Int64;
begin
  if FFreqs[Band] < 0 then
  begin
    SetStatus('先に「本体の周波数を読む」を押してください');
    Exit;
  end;
  Step := Steps[StepCombo.ItemIndex];
  Hz := FFreqs[Band] + Direction * Step;
  if (Hz < 0) or (Hz > MaxHz) then
  begin
    SetStatus('周波数がプロトコルの範囲外です');
    Exit;
  end;
  Request(Hz);
end;

{ 無線機のステップをステップ欄に表示する（OnChangeは起きない） }
procedure TMainFrm.ShowStep(StepHz: Int64);
var
  I: Integer;
begin
  for I := 0 to High(Steps) do
    if Steps[I] = StepHz then
      StepCombo.ItemIndex := I;
end;

{ ステップ欄を変えたら無線機にも設定し、実際に設定されたステップに表示を合わせる }
procedure TMainFrm.StepComboChange(Sender: TObject);
var
  Want, Actual: Int64;
begin
  if not FConnected or FBusy then
    Exit;
  Want := Steps[StepCombo.ItemIndex];
  Actual := SetStep(FPort, Band, Want);
  if Actual < 0 then
    SetStatus('無線機のステップを確かめられませんでした')
  else
  begin
    ShowStep(Actual);
    if Actual = Want then
      SetStatus('無線機のステップを ' + StepCombo.Text + ' にしました')
    else
      SetStatus('無線機が ' + FormatFloat('0.##', Want / 1000) + ' kHz を受け付けなかったので、' +
        StepCombo.Text + ' のままです');
  end;
end;

procedure TMainFrm.UpButtonClick(Sender: TObject);
begin
  Tune(1);
end;

procedure TMainFrm.DownButtonClick(Sender: TObject);
begin
  Tune(-1);
end;

procedure TMainFrm.RefreshButtonClick(Sender: TObject);
begin
  Request(-1);
end;

procedure TMainFrm.FillWidths;
var
  W: string;
begin
  WidthCombo.Items.Clear;
  for W in WidthsOf(ModeCombo.ItemIndex) do
    if W = '0' then
      WidthCombo.Items.Add('wide')
    else
      WidthCombo.Items.Add(W + ' kHz');
  WidthCombo.ItemIndex := 0;
end;

{ thsdrに送るコマンド。wideは各モードで「フィルタなし」になる値を送る。 }
function TMainFrm.DemodCommand: string;
var
  Param: Integer;
begin
  Param := StrToInt(WidthsOf(ModeCombo.ItemIndex)[WidthCombo.ItemIndex]);
  if Param = 0 then
    case ModeCombo.ItemIndex of
      0: Param := 14;
      1, 2: Param := 5;
    else
      Param := 9;
    end;
  Result := Format('%s %d', [ModeCommands[ModeCombo.ItemIndex], Param]);
end;

{ thsdrにコマンドを1行送る。無線機の接続状態とは関係なく送れる。 }
procedure TMainFrm.SendToThsdr(const Command: string);
var
  Err: string;
begin
  if Assigned(FThsdr) and FThsdr.SendLine(Command) then
    DemodStatus.Caption := '送信: ' + Command  // GUIが起動したthsdrには標準入力で送る
  else if SendText(CommandPipe, Command + #10, Err) then
    DemodStatus.Caption := '送信: ' + Command
  else
    DemodStatus.Caption := 'thsdrに届きません（' + Err + '）';
end;

procedure TMainFrm.ModeComboChange(Sender: TObject);
begin
  FillWidths;
  SendToThsdr(DemodCommand);
  ApplyRadioMode;
end;

{ 接続したとき：無線機がAM/LSB/USBならGUIをそれに合わせ、それ以外（FMなど）なら
  GUIのモードを無線機に設定する }
procedure TMainFrm.SyncModeOnConnect;
var
  Mode, I: Integer;
begin
  Mode := QueryMode(FPort, Band);
  I := -1;
  case Mode of
    2: I := 0;  // AM
    4: I := 1;  // USB
    3: I := 2;  // LSB
  end;
  if I < 0 then
  begin
    ApplyRadioMode;
    Exit;
  end;
  if (I <> ModeCombo.ItemIndex) and not (ModeCombo.ItemIndex in [3, 4 ]) or
    ((ModeCombo.ItemIndex in [3, 4]) and (Mode <> 2)) then
  begin
    ModeCombo.ItemIndex := I;
    FillWidths;
    if FThsdrSyncAt = 0 then
      SendToThsdr(DemodCommand);  // 起動直後なら初期設定で送られる
  end;
end;

{ GUIのモードを無線機にも設定する。モードで使えるステップが変わるので、ステップも読み直す。 }
procedure TMainFrm.ApplyRadioMode;
var
  Want, Actual: Integer;
  Step: Int64;
begin
  if not FConnected or FBusy then
    Exit;
  Want := RadioModes[ModeCombo.ItemIndex];
  Actual := SetMode(FPort, Band, Want);
  if Actual <> Want then
    SetStatus('無線機のモードを変えられませんでした（無線機側のモード番号: ' + IntToStr(Actual) + '）')
  else
    SetStatus('無線機のモードを ' + RadioModeName(Actual) + ' にしました');
  Step := QueryStep(FPort, Band);
  if Step > 0 then
    ShowStep(Step);
end;

procedure TMainFrm.WidthComboChange(Sender: TObject);
begin
  SendToThsdr(DemodCommand);
end;

{ スペクトラム表示が動いていなければ起動し、少し待ってからIFの送信を始める }
procedure TMainFrm.IfOutButtonClick(Sender: TObject);
begin
  if SpectrumRunning then
    SendToThsdr('IFOUT ifout')
  else
  begin
    StartSpectrum;
    if SpectrumRunning then
    begin
      FIfOutAt := GetTickCount64 + 1000;
      DemodStatus.Caption := 'スペクトラム表示を起動しました';
    end;
  end;
end;

procedure TMainFrm.RssiData(const Data: TBytes);
var
  V: Single;
begin
  // thsdrはネイティブエンディアンのf32を1個ずつ送る。複数届いたら最新を使う。
  if Length(Data) < 4 then
    Exit;
  Move(Data[Length(Data) - 4], V, 4);
  if not IsNan(V) and not IsInfinite(V) and (V >= 0) then
  begin
    FRssi := V;
    FRssiAt := GetTickCount64;
  end;
end;

procedure TMainFrm.RssiError(const Msg: string);
begin
  RssiValue.Caption := Msg;
end;

{ S9からのdB値を、メーター上の位置（0..1）に変える。S0〜S9が左60%、+60 dBまでが右40%。 }
function MeterPos(Db: Double): Double;
begin
  if Db <= 0 then
    Result := 0.6 * (Db + 9 * DbPerS) / (9 * DbPerS)
  else
    Result := 0.6 + 0.4 * Db / 60;
  Result := EnsureRange(Result, 0, 1);
end;

{ S9からのdB値を「S7」「S9+20dB」のような表記にする }
function MeterText(Db: Double): string;
begin
  if Db <= 0 then
    Result := Format('S%d', [EnsureRange(Round(9 + Db / DbPerS), 0, 9)])
  else
    Result := Format('S9+%d dB', [Round(Db)]);
end;

procedure TMainFrm.SMeterPaint(Sender: TObject);
const
  Labels: array[0..7] of string = ('1', '3', '5', '7', '9', '+20', '+40', '+60');
  LabelDb: array[0..7] of Double = (-48, -36, -24, -12, 0, 20, 40, 60);
var
  C: TCanvas;
  W, BarTop, BarH, X, I: Integer;
begin
  C := SMeter.Canvas;
  W := SMeter.Width;
  BarTop := 18;
  BarH := SMeter.Height - BarTop - 2;
  C.Brush.Color := clBtnFace;
  C.FillRect(0, 0, W, SMeter.Height);
  // 目盛り（S9までは黒、S9より上は赤）
  C.Font.Height := -11;
  for I := 0 to High(Labels) do
  begin
    X := Round(MeterPos(LabelDb[I]) * (W - 1));
    if LabelDb[I] > 0 then
      C.Font.Color := clRed
    else
      C.Font.Color := clBlack;
    C.Brush.Style := bsClear;
    C.TextOut(EnsureRange(X - C.TextWidth(Labels[I]) div 2, 0, W - C.TextWidth(Labels[I])), 0, Labels[I]);
    C.Pen.Color := C.Font.Color;
    C.Line(X, BarTop - 4, X, BarTop);
  end;
  C.Brush.Style := bsSolid;
  // 背景と針（バー）
  C.Brush.Color := clWhite;
  C.Pen.Color := clGray;
  C.Rectangle(0, BarTop, W, BarTop + BarH);
  if not IsNan(FMeterDb) then
  begin
    X := Round(MeterPos(FMeterDb) * (W - 2));
    C.Brush.Color := clGreen;
    C.FillRect(1, BarTop + 1, Min(X, Round(0.6 * (W - 2))) + 1, BarTop + BarH - 1);
    if FMeterDb > 0 then
    begin
      C.Brush.Color := clRed;
      C.FillRect(Round(0.6 * (W - 2)) + 1, BarTop + 1, X + 1, BarTop + BarH - 1);
    end;
  end;
end;

procedure TMainFrm.PollTimerTimer(Sender: TObject);
var
  Db: Double;
  Err: string;
begin
  PollThsdr;
  Db := NaN;
  if FConnected and (FRssiAt > 0) and (GetTickCount64 - FRssiAt < 2000) then
  begin
    // RSSIは平均振幅なので20log10でdBFSにする
    if FRssi > 0 then
      Db := 20 * Log10(FRssi) - S9Dbfs
    else
      Db := -9 * DbPerS;
    RssiValue.Caption := MeterText(Db);
  end
  else if FConnected and RssiCheck.Checked then
  begin
    RssiValue.Caption := 'waiting / stale';
    // 3秒届かなければ、thsdrにRSSIの送信を頼み直す
    if Assigned(FRssiListener) and Assigned(FThsdr) and FThsdr.Running and
      (FThsdrSyncAt = 0) and (GetTickCount64 - FRssiAskAt > 3000) then
    begin
      FRssiAskAt := GetTickCount64;
      FThsdr.SendLine('RSSI rssi');
    end;
  end
  else
    RssiValue.Caption := '';
  if (IsNan(Db) <> IsNan(FMeterDb)) or (not IsNan(Db) and (Abs(Db - FMeterDb) > 0.2)) then
  begin
    FMeterDb := Db;
    SMeter.Invalidate;
  end;
  if not FConnected then
    Exit;
  // 表示中バンドの周波数をスペクトラム表示へ送る（表示が後から起動しても届くよう再試行）
  if (FFreqs[Band] >= 0) and (FSpectrumSent <> FFreqs[Band]) then
    if SendText(FreqPipe, IntToStr(FFreqs[Band]) + #10, Err) then
      FSpectrumSent := FFreqs[Band];
end;

end.
