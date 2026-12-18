unit radio;

{ TH-D75のシリアル制御（周波数の設定・問い合わせ）
  examples/radio_ui/protocol.rs と同じ仕様。根拠は THD75/analysis/TH-D75_serial_protocol_ja.md
  （実機未検証）。通信条件は115200 bps、8N1、フロー制御なし、DTR/RTS有効。 }

{$mode objfpc}{$H+}

interface

uses
  Classes, SysUtils, serial;

const
  MaxHz = Int64(9999999999);  // プロトコル上の10桁Hz

type
  TFrequencyEvent = procedure(Band: Integer; Hz: Int64) of object;
  TMessageEvent = procedure(const Msg: string) of object;

  { 1回の要求（読み取り、または設定と読み戻し）を別スレッドで実行する。
    結果はメインスレッドで OnFrequency → OnStatus → OnDone の順に通知する。 }
  TRadioRequest = class(TThread)
  private
    FPort: TSerialHandle;
    FBand: Integer;
    FSetHz: Int64;  // -1なら読み取りのみ
    FHz: Int64;
    FMsg: string;
    FOnFrequency: TFrequencyEvent;
    FOnStatus: TMessageEvent;
    FOnDone: TNotifyEvent;
    procedure NotifyFrequency;
    procedure NotifyStatus;
    procedure NotifyDone;
    function Exchange: string;
  protected
    procedure Execute; override;
  public
    constructor Create(Port: TSerialHandle; Band: Integer; SetHz: Int64;
      OnFrequency: TFrequencyEvent; OnStatus: TMessageEvent; OnDone: TNotifyEvent);
  end;

function ParseMHz(const Text: string; out Hz: Int64; out Err: string): Boolean;
function SetCommand(Band: Integer; Hz: Int64): string;
function QueryCommand(Band: Integer): string;
function ParseFQ(const Line: string; Band: Integer; out Hz: Int64): Boolean;

function OpenRadio(const PortName: string; SendInit: Boolean; out Port: TSerialHandle;
  out Err: string): Boolean;
procedure CloseRadio(Port: TSerialHandle);

implementation

function AllDigits(const S: string): Boolean;
var
  C: Char;
begin
  for C in S do
    if not (C in ['0'..'9']) then
      Exit(False);
  Result := True;
end;

{ MHz（小数6桁まで）をHzに変換する。浮動小数点を使わず、指数表記も受け付けない。 }
function ParseMHz(const Text: string; out Hz: Int64; out Err: string): Boolean;
var
  S, Whole, Fraction: string;
  P: Integer;
  W, F: Int64;
begin
  Result := False;
  Hz := 0;
  Err := 'MHz単位で、小数点以下6桁までで入力してください';
  S := Trim(Text);
  P := Pos('.', S);
  if P > 0 then
  begin
    Whole := Copy(S, 1, P - 1);
    Fraction := Copy(S, P + 1, Length(S));
  end
  else
  begin
    Whole := S;
    Fraction := '';
  end;
  if (Whole = '') or not AllDigits(Whole) or (Length(Fraction) > 6) or
    not AllDigits(Fraction) then
    Exit;
  // 先頭の0を除いて5桁以上なら10桁Hzを超える（長い数字での桁あふれも防ぐ）
  while (Length(Whole) > 1) and (Whole[1] = '0') do
    Delete(Whole, 1, 1);
  if Length(Whole) > 4 then
  begin
    Err := '周波数が10桁（Hz）を超えています';
    Exit;
  end;
  W := StrToInt64(Whole);
  F := 0;
  if Fraction <> '' then
    F := StrToInt64(Fraction + StringOfChar('0', 6 - Length(Fraction)));
  Hz := W * 1000000 + F;
  if Hz > MaxHz then
  begin
    Err := '周波数が10桁（Hz）を超えています';
    Exit;
  end;
  Err := '';
  Result := True;
end;

function SetCommand(Band: Integer; Hz: Int64): string;
begin
  Result := Format('FQ %d,%.10d'#13, [Band, Hz]);
end;

function QueryCommand(Band: Integer): string;
begin
  Result := Format('FQ %d'#13, [Band]);
end;

{ "FQ b,nnnnnnnnnn" のうち、指定バンドのものだけを受け付ける。 }
function ParseFQ(const Line: string; Band: Integer; out Hz: Int64): Boolean;
var
  Prefix, Digits: string;
begin
  Result := False;
  Hz := 0;
  Prefix := Format('FQ %d,', [Band]);
  if Copy(Line, 1, Length(Prefix)) <> Prefix then
    Exit;
  Digits := Copy(Line, Length(Prefix) + 1, Length(Line));
  if (Length(Digits) <> 10) or not AllDigits(Digits) then
    Exit;
  Hz := StrToInt64(Digits);
  Result := True;
end;

function WriteText(Port: TSerialHandle; const S: string): Boolean;
begin
  Result := (S = '') or (SerWrite(Port, S[1], Length(S)) = Length(S));
end;

function OpenRadio(const PortName: string; SendInit: Boolean; out Port: TSerialHandle;
  out Err: string): Boolean;
var
  Name: string;
begin
  Result := False;
  Err := '';
  Name := Trim(PortName);
  {$IFDEF WINDOWS}
  // COM10以上も開けるようにデバイス名前空間で指定する
  if Copy(Name, 1, 2) <> '\\' then
    Name := '\\.\' + Name;
  {$ENDIF}
  Port := SerOpen(Name);
  if Port = 0 then
  begin
    Err := PortName + ' を開けません';
    Exit;
  end;
  SerSetParams(Port, 115200, 8, NoneParity, 1, []);
  SerSetDTR(Port, True);
  SerSetRTS(Port, True);
  if SendInit then
  begin
    // ARFC-D75の初期化列（解析資料のとおり）
    WriteText(Port, #13#13);
    Sleep(300);
    WriteText(Port, #3#13#13'TC 1'#13#13#13);
  end;
  Result := True;
end;

procedure CloseRadio(Port: TSerialHandle);
begin
  if Port <> 0 then
    SerClose(Port);
end;

{ 1秒以内に指定バンドのFQ応答を待つ。他のコマンドや他バンドの応答は読み捨てる。 }
function ReadFrequency(Port: TSerialHandle; Band: Integer; out Hz: Int64): string;
var
  Buffer, Line: string;
  B: Byte;
  Deadline: QWord;
  P: Integer;
begin
  Buffer := '';
  Hz := 0;
  Deadline := GetTickCount64 + 1000;
  while GetTickCount64 < Deadline do
  begin
    if SerReadTimeout(Port, B, 100) = 1 then
    begin
      Buffer := Buffer + Chr(B);
      if Length(Buffer) > 4096 then
        Exit('シリアル応答が長すぎます');
      P := Pos(#13, Buffer);
      while P > 0 do
      begin
        Line := Copy(Buffer, 1, P - 1);
        Delete(Buffer, 1, P);
        if (Line = 'N') or (Line = '?') then
          Exit('無線機がコマンドを拒否しました');
        if ParseFQ(Line, Band, Hz) then
          Exit('');
        P := Pos(#13, Buffer);
      end;
    end;
  end;
  Result := 'FQ応答がありません（タイムアウト）';
end;

{ TRadioRequest }

constructor TRadioRequest.Create(Port: TSerialHandle; Band: Integer; SetHz: Int64;
  OnFrequency: TFrequencyEvent; OnStatus: TMessageEvent; OnDone: TNotifyEvent);
begin
  FPort := Port;
  FBand := Band;
  FSetHz := SetHz;
  FOnFrequency := OnFrequency;
  FOnStatus := OnStatus;
  FOnDone := OnDone;
  FreeOnTerminate := True;
  inherited Create(False);
end;

function TRadioRequest.Exchange: string;
var
  Hz: Int64;
begin
  SerFlushInput(FPort);
  if FSetHz >= 0 then
  begin
    if not WriteText(FPort, SetCommand(FBand, FSetHz)) then
      Exit('シリアル送信に失敗しました');
    // 設定コマンドに応答しない機種もあるため、タイムアウトなら問い合わせへ進む
    Result := ReadFrequency(FPort, FBand, Hz);
    if (Result <> '') and (Pos('タイムアウト', Result) = 0) then
      Exit;
  end;
  if not WriteText(FPort, QueryCommand(FBand)) then
    Exit('シリアル送信に失敗しました');
  Result := ReadFrequency(FPort, FBand, Hz);
  if Result <> '' then
    Exit;
  FHz := Hz;
  Synchronize(@NotifyFrequency);
  if (FSetHz >= 0) and (FSetHz <> Hz) then
    Exit(Format('読み戻し値が異なります: %.6f MHz', [Hz / 1e6]));
  Result := '無線機から周波数を読み戻しました';
end;

procedure TRadioRequest.Execute;
begin
  FMsg := Exchange;
  Synchronize(@NotifyStatus);
  Synchronize(@NotifyDone);
end;

procedure TRadioRequest.NotifyFrequency;
begin
  if Assigned(FOnFrequency) then
    FOnFrequency(FBand, FHz);
end;

procedure TRadioRequest.NotifyStatus;
begin
  if Assigned(FOnStatus) then
    FOnStatus(FMsg);
end;

procedure TRadioRequest.NotifyDone;
begin
  if Assigned(FOnDone) then
    FOnDone(Self);
end;

end.
