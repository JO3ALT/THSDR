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
  ComCtrls, serial, radio, ipc;

type

  { TMainFrm }

  TMainFrm = class(TForm)
    { 接続 }
    ConnectionGroup: TGroupBox;
    PortLabel: TLabel;
    PortCombo: TComboBox;
    DemoCheck: TCheckBox;
    InitCheck: TCheckBox;
    RssiCheck: TCheckBox;
    ConnectButton: TButton;
    { 周波数 }
    FrequencyGroup: TGroupBox;
    FreqDisplay: TLabel;
    BandRadio: TRadioGroup;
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
    RssiBar: TProgressBar;
    RssiValue: TLabel;
    { 信号処理（thsdr） }
    DemodGroup: TGroupBox;
    ModeLabel: TLabel;
    ModeCombo: TComboBox;
    WidthLabel: TLabel;
    WidthCombo: TComboBox;
    ResendButton: TButton;
    IfOutButton: TButton;
    DemodStatus: TLabel;
    { 状態 }
    StatusBar: TStatusBar;
    PollTimer: TTimer;
    procedure FormCreate(Sender: TObject);
    procedure FormDestroy(Sender: TObject);
    procedure ConnectButtonClick(Sender: TObject);
    procedure DemoCheckChange(Sender: TObject);
    procedure BandRadioClick(Sender: TObject);
    procedure SetButtonClick(Sender: TObject);
    procedure FreqEditKeyPress(Sender: TObject; var Key: Char);
    procedure UpButtonClick(Sender: TObject);
    procedure DownButtonClick(Sender: TObject);
    procedure RefreshButtonClick(Sender: TObject);
    procedure ModeComboChange(Sender: TObject);
    procedure WidthComboChange(Sender: TObject);
    procedure ResendButtonClick(Sender: TObject);
    procedure IfOutButtonClick(Sender: TObject);
    procedure PollTimerTimer(Sender: TObject);
  private
    FConnected: Boolean;
    FDemo: Boolean;
    FBusy: Boolean;
    FPort: TSerialHandle;
    FFreqs: array[0..1] of Int64;  // バンドごとの読み戻し周波数（-1は不明）
    FRssiListener: TPipeListener;
    FRssi: Single;
    FRssiAt: QWord;                // RSSIを受けた時刻（0は未受信）
    FSpectrumSent: Int64;          // スペクトラム表示へ送った周波数（-1は未送信）
    FStarted: QWord;
    procedure FillWidths;
    function DemodCommand: string;
    function Band: Integer;
    procedure SetStatus(const Msg: string);
    procedure UpdateControls;
    procedure UpdateFrequency;
    procedure Request(SetHz: Int64);
    procedure Tune(Direction: Integer);
    procedure SendToThsdr(const Command: string);
    procedure Disconnect;
    { 無線機・パイプからの通知（メインスレッド） }
    procedure RadioFrequency(ABand: Integer; Hz: Int64);
    procedure RadioStatus(const Msg: string);
    procedure RadioDone(Sender: TObject);
    procedure RssiData(const Data: TBytes);
    procedure RssiError(const Msg: string);
  public
  end;

const
  { UIのステップ（Hz）。StepComboの並びと同じ順。 }
  Steps: array[0..8] of Int64 = (1, 10, 20, 100, 500, 1000, 5000, 10000, 100000);

  { 復調モード：thsdrのコマンド名。ModeComboの並びと同じ順。 }
  ModeCommands: array[0..4] of string = ('AM', 'USB', 'LSB', 'AMUSB', 'AMLSB');

  { デモモードの初期周波数（TUIと同じ：A=145 MHz、B=7.1 MHz） }
  DemoFreqs: array[0..1] of Int64 = (145000000, 7100000);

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
  {$IFDEF WINDOWS}
  PortCombo.Text := 'COM5';
  {$ELSE}
  PortCombo.Text := '/dev/ttyACM0';
  {$ENDIF}
  FFreqs[0] := -1;
  FFreqs[1] := -1;
  FSpectrumSent := -1;
  FStarted := GetTickCount64;
  StepCombo.ItemIndex := 5;  // 1 kHz
  ModeCombo.ItemIndex := 0;  // AM
  FillWidths;
  WidthCombo.ItemIndex := 2; // 11 kHz（thsdrの起動時設定）
  DemodStatus.Caption := '未送信（モード・帯域を変えると送信）';
  UpdateControls;
  UpdateFrequency;
  SetStatus('未接続');
end;

procedure TMainFrm.FormDestroy(Sender: TObject);
begin
  Disconnect;
end;

function TMainFrm.Band: Integer;
begin
  Result := BandRadio.ItemIndex;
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
  BandRadio.Enabled := Ready;
  ConnectButton.Enabled := not FBusy;
  if FConnected then
    ConnectButton.Caption := '切断'
  else
    ConnectButton.Caption := '接続';
  PortCombo.Enabled := not FConnected and not DemoCheck.Checked;
  InitCheck.Enabled := not FConnected and not DemoCheck.Checked;
  DemoCheck.Enabled := not FConnected;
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
  FDemo := DemoCheck.Checked;
  if not FDemo then
  begin
    if not OpenRadio(PortCombo.Text, InitCheck.Checked, FPort, Err) then
    begin
      SetStatus(Err);
      Exit;
    end;
    // RSSIはthsdrが接続してくるので、こちらで待ち受ける
    if RssiCheck.Checked then
      FRssiListener := TPipeListener.Create(RssiPipe, @RssiData, @RssiError);
  end;
  FConnected := True;
  FRssiAt := 0;
  if FDemo then
    SetStatus('デモ：無線機は接続されていません（周波数・RSSIは模擬）')
  else
    SetStatus(PortCombo.Text + ' に接続しました');
  Request(-1);  // 選択中バンドの周波数を問い合わせる
end;

procedure TMainFrm.Disconnect;
begin
  if Assigned(FRssiListener) then
  begin
    FRssiListener.Shutdown;
    FreeAndNil(FRssiListener);
  end;
  if FConnected and not FDemo then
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

procedure TMainFrm.DemoCheckChange(Sender: TObject);
begin
  UpdateControls;
end;

{ 周波数の読み取り（SetHz < 0）または設定と読み戻し }
procedure TMainFrm.Request(SetHz: Int64);
begin
  if not FConnected or FBusy then
    Exit;
  if FDemo then
  begin
    if FFreqs[Band] < 0 then
      FFreqs[Band] := DemoFreqs[Band];
    if SetHz >= 0 then
      FFreqs[Band] := SetHz;
    UpdateFrequency;
    SetStatus('デモ：模擬周波数です（無線機は接続されていません）');
    UpdateControls;
    Exit;
  end;
  FBusy := True;
  UpdateControls;
  SetStatus('無線機の応答を待っています...');
  TRadioRequest.Create(FPort, Band, SetHz, @RadioFrequency, @RadioStatus, @RadioDone);
end;

procedure TMainFrm.RadioFrequency(ABand: Integer; Hz: Int64);
begin
  FFreqs[ABand] := Hz;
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
end;

procedure TMainFrm.BandRadioClick(Sender: TObject);
begin
  FreqEdit.Clear;
  UpdateFrequency;
  Request(-1);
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
  end
  else if not (Key in ['0'..'9', '.', #8]) then
    Key := #0;  // 数字と小数点、BackSpaceのみ
end;

{ 最後に読み取った周波数からステップ分だけ上下させる }
procedure TMainFrm.Tune(Direction: Integer);
var
  Hz: Int64;
begin
  if FFreqs[Band] < 0 then
  begin
    SetStatus('先に周波数を読み取ってください（再取得）');
    Exit;
  end;
  Hz := FFreqs[Band] + Direction * Steps[StepCombo.ItemIndex];
  if (Hz < 0) or (Hz > MaxHz) then
  begin
    SetStatus('周波数がプロトコルの範囲外です');
    Exit;
  end;
  Request(Hz);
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
  if FConnected and FDemo then
    DemodStatus.Caption := 'デモ：未送信 ' + Command
  else if SendText(CommandPipe, Command + #10, Err) then
    DemodStatus.Caption := '送信: ' + Command
  else
    DemodStatus.Caption := 'thsdrに届きません（' + Err + '）';
end;

procedure TMainFrm.ModeComboChange(Sender: TObject);
begin
  FillWidths;
  SendToThsdr(DemodCommand);
end;

procedure TMainFrm.WidthComboChange(Sender: TObject);
begin
  SendToThsdr(DemodCommand);
end;

procedure TMainFrm.ResendButtonClick(Sender: TObject);
begin
  SendToThsdr(DemodCommand);
end;

procedure TMainFrm.IfOutButtonClick(Sender: TObject);
begin
  SendToThsdr('IFOUT ifout');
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

procedure TMainFrm.PollTimerTimer(Sender: TObject);
var
  Bars: Integer;
  Err: string;
begin
  if not FConnected then
  begin
    RssiBar.Position := 0;
    Exit;
  end;
  // デモ：時間とともに変化する模擬RSSI（TUIと同じ式）
  if FDemo and RssiCheck.Checked then
  begin
    FRssi := 1e-10 * Power(10, 5.5 + 3.5 * Sin((GetTickCount64 - FStarted) / 1000 * 0.8));
    FRssiAt := GetTickCount64;
  end;
  if (FRssiAt > 0) and (GetTickCount64 - FRssiAt < 2000) then
  begin
    if FRssi > 0 then
      Bars := EnsureRange(Round(Log10(FRssi / 1e-10)), 0, 11)
    else
      Bars := 0;
    RssiBar.Position := Bars;
    RssiValue.Caption := Format('%.3e', [FRssi]);
  end
  else
  begin
    RssiBar.Position := 0;
    if RssiCheck.Checked then
      RssiValue.Caption := 'waiting / stale';
  end;
  // 表示中バンドの周波数をスペクトラム表示へ送る（表示が後から起動しても届くよう再試行）
  if (FFreqs[Band] >= 0) and (FSpectrumSent <> FFreqs[Band]) then
    if SendText(FreqPipe, IntToStr(FFreqs[Band]) + #10, Err) then
      FSpectrumSent := FFreqs[Band];
end;

end.
