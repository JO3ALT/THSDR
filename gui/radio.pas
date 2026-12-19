unit radio;

{ TH-D75のシリアル制御（周波数の設定・問い合わせ）
  examples/radio_ui/protocol.rs と同じ仕様。根拠は THD75/analysis/TH-D75_serial_protocol_ja.md
  （実機未検証）。通信条件は115200 bps、8N1、フロー制御なし、DTR/RTS有効。 }

{$mode objfpc}{$H+}

interface

uses
  Classes, SysUtils, serial{$IFDEF WINDOWS}, Registry{$ELSE}, BaseUnix{$ENDIF};

const
  MaxHz = Int64(9999999999);  // プロトコル上の10桁Hz

type
  { StepHzは無線機の周波数ステップ（不明なら-1） }
  TFrequencyEvent = procedure(Band: Integer; Hz, StepHz: Int64) of object;
  TMessageEvent = procedure(const Msg: string) of object;

  { 1回の要求（読み取り、または設定と読み戻し）を別スレッドで実行する。
    結果はメインスレッドで OnFrequency → OnStatus → OnDone の順に通知する。 }
  TRadioRequest = class(TThread)
  private
    FPort: TSerialHandle;
    FBand: Integer;
    FSetHz: Int64;  // -1なら読み取りのみ
    FHz: Int64;
    FStepHz: Int64;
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
{ 無線機のバンドの周波数ステップ（SF）をHzで返す。わからなければ-1。 }
function QueryStep(Port: TSerialHandle; Band: Integer): Int64;
{ 無線機のステップを設定する（SF）。設定後に読み戻した実際のステップを返す（不明なら-1）。 }
function SetStep(Port: TSerialHandle; Band: Integer; StepHz: Int64): Int64;
{ 無線機のモード（MD）。0=FM 1=DV 2=AM 3=LSB 4=USB 5=CW。わからなければ-1。 }
function QueryMode(Port: TSerialHandle; Band: Integer): Integer;
{ モードを設定し、読み戻した実際のモードを返す }
function SetMode(Port: TSerialHandle; Band, Mode: Integer): Integer;
function SetCommand(Band: Integer; Hz: Int64): string;
function QueryCommand(Band: Integer): string;
function ParseFQ(const Line: string; Band: Integer; out Hz: Int64): Boolean;

function OpenRadio(const PortName: string; SendInit: Boolean; out Port: TSerialHandle;
  out Err: string): Boolean;
function SetIfOutput(Port: TSerialHandle; out Msg: string): Boolean;
{ 操作バンド（BC）を問い合わせる。0=A、1=B、応答がなければ-1。 }
function QueryOperatingBand(Port: TSerialHandle): Integer;
procedure CloseRadio(Port: TSerialHandle);
{ PCのシリアルポートの一覧 }
procedure ListSerialPorts(Ports: TStrings);
{ 名前に TH-D75 を含むデバイスのポート名を返す（なければ空）。ポートは開かない。 }
function FindRadioPort(Ports: TStrings): string;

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

{ 入力の揺れをならす：全角数字・全角ピリオド・句点・カンマを半角の数字と小数点にし、
  空白と単位（MHz/kHz/Hz）を取り除く。単位が付いていればAUnitに返す（なければ空）。 }
function NormalizeInput(const Text: string; out AUnit: string): string;
var
  S, L: string;
  I: Integer;
begin
  S := Text;
  for I := 0 to 9 do
    S := StringReplace(S, UTF8Encode(WideChar($FF10 + I)), Chr(Ord('0') + I), [rfReplaceAll]);
  S := StringReplace(S, UTF8Encode(WideChar($FF0E)), '.', [rfReplaceAll]);  // ．
  S := StringReplace(S, UTF8Encode(WideChar($3002)), '.', [rfReplaceAll]);  // 。
  S := StringReplace(S, UTF8Encode(WideChar($FF0C)), '.', [rfReplaceAll]);  // ，
  S := StringReplace(S, ',', '.', [rfReplaceAll]);
  S := StringReplace(S, UTF8Encode(WideChar($3000)), '', [rfReplaceAll]);   // 全角空白
  S := StringReplace(S, ' ', '', [rfReplaceAll]);
  L := LowerCase(S);
  AUnit := '';
  if (Length(L) > 3) and (Copy(L, Length(L) - 2, 3) = 'mhz') then
    AUnit := 'mhz'
  else if (Length(L) > 3) and (Copy(L, Length(L) - 2, 3) = 'khz') then
    AUnit := 'khz'
  else if (Length(L) > 2) and (Copy(L, Length(L) - 1, 2) = 'hz') then
    AUnit := 'hz';
  if AUnit <> '' then
    Delete(S, Length(S) - Length(AUnit) + 1, Length(AUnit));
  Result := S;
end;

{ 周波数の入力をHzに変換する。浮動小数点を使わず、指数表記も受け付けない。
  単位がなければMHzとみなす。ただし小数点がなく、TH-D75の受信範囲（〜524 MHz）を
  大きく超える値は、1300000以上ならHz、1300以上ならkHzと判断する。
  1 Hzより細かい桁は切り捨てる。 }
function ParseMHz(const Text: string; out Hz: Int64; out Err: string): Boolean;
var
  S, AUnit, Whole, Fraction: string;
  P, Scale: Integer;  // Scale：単位の桁数（MHz=6、kHz=3、Hz=0）
  W, F: Int64;
begin
  Result := False;
  Hz := 0;
  Err := '周波数を数字で入力してください（例: 145、433.5、7100kHz）';
  S := NormalizeInput(Text, AUnit);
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
  if (Whole = '') and (Fraction = '') then
    Exit;
  if Whole = '' then
    Whole := '0';
  if not AllDigits(Whole) or not AllDigits(Fraction) then
    Exit;
  while (Length(Whole) > 1) and (Whole[1] = '0') do
    Delete(Whole, 1, 1);
  if Length(Whole) > 10 then
  begin
    Err := '周波数が10桁（Hz）を超えています';
    Exit;
  end;
  W := StrToInt64(Whole);
  if AUnit = 'mhz' then
    Scale := 6
  else if AUnit = 'khz' then
    Scale := 3
  else if AUnit = 'hz' then
    Scale := 0
  else if (P = 0) and (W >= 1300000) then
    Scale := 0
  else if (P = 0) and (W >= 1300) then
    Scale := 3
  else
    Scale := 6;
  Fraction := Copy(Fraction, 1, Scale);  // 1 Hzより細かい桁は切り捨て
  F := 0;
  if Fraction <> '' then
    F := StrToInt64(Fraction + StringOfChar('0', Scale - Length(Fraction)));
  case Scale of
    6: Hz := W * 1000000 + F;
    3: Hz := W * 1000 + F;
  else
    Hz := W;
  end;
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

{ 受信がQuietMsの間途切れるまで（最長MaxMs）読み捨てる }
procedure DrainInput(Port: TSerialHandle; QuietMs, MaxMs: Integer);
var
  B: Byte;
  Deadline: QWord;
begin
  Deadline := GetTickCount64 + QWord(MaxMs);
  while (GetTickCount64 < Deadline) and (SerReadTimeout(Port, B, QuietMs) = 1) do
    ;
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
    // 初期化列への応答（'?'が複数）は遅れて届くので、途切れるまで読み捨てる。
    // 残すと後の要求がこれを自分への応答と取り違える。
    DrainInput(Port, 300, 2000);
  end;
  Result := True;
end;

{ USB音声をIF出力（12 kHz IF）に切り替える：IO 1。
  無線機側でBバンド・シングルバンド表示・メニューNo.102「IF」になっていないと拒否される。 }
function SetIfOutput(Port: TSerialHandle; out Msg: string): Boolean;
var
  Line: string;
  B: Byte;
  Deadline: QWord;
begin
  Result := False;
  SerFlushInput(Port);
  if not WriteText(Port, 'IO 1'#13) then
  begin
    Msg := 'IF出力の切り替えを送れません';
    Exit;
  end;
  Line := '';
  Deadline := GetTickCount64 + 1000;
  while GetTickCount64 < Deadline do
    if SerReadTimeout(Port, B, 100) = 1 then
    begin
      if B <> 13 then
      begin
        Line := Line + Chr(B);
        Continue;
      end;
      if Line = 'IO 1' then
      begin
        Msg := 'IF出力（IO 1）に切り替えました';
        Exit(True);
      end;
      if (Line = 'N') or (Line = '?') then
      begin
        Msg := 'IF出力を拒否されました（Bバンド・シングルバンド表示・メニューNo.102を確認）';
        Exit;
      end;
      Line := '';
    end;
  Msg := 'IF出力の切り替えに応答がありません';
end;

function QueryOperatingBand(Port: TSerialHandle): Integer;
var
  Line: string;
  B: Byte;
  Deadline: QWord;
begin
  Result := -1;
  SerFlushInput(Port);
  if not WriteText(Port, 'BC'#13) then
    Exit;
  Line := '';
  Deadline := GetTickCount64 + 1000;
  while GetTickCount64 < Deadline do
    if SerReadTimeout(Port, B, 100) = 1 then
    begin
      if B <> 13 then
      begin
        Line := Line + Chr(B);
        Continue;
      end;
      if Line = 'BC 0' then
        Exit(0);
      if Line = 'BC 1' then
        Exit(1);
      Line := '';
    end;
end;

procedure CloseRadio(Port: TSerialHandle);
begin
  if Port <> 0 then
    SerClose(Port);
end;

function PortNumber(const Name: string): Integer;
var
  I: Integer;
begin
  I := Length(Name);
  while (I > 0) and (Name[I] in ['0'..'9']) do
    Dec(I);
  Result := StrToIntDef(Copy(Name, I + 1, MaxInt), MaxInt);
end;

function ComparePorts(List: TStringList; A, B: Integer): Integer;
begin
  Result := PortNumber(List[A]) - PortNumber(List[B]);
  if Result = 0 then
    Result := CompareStr(List[A], List[B]);
end;

procedure ListSerialPorts(Ports: TStrings);
var
  List: TStringList;
{$IFDEF WINDOWS}
  Reg: TRegistry;
  Names: TStringList;
  N: string;
{$ELSE}
  SR: TSearchRec;
  Pattern: string;
{$ENDIF}
begin
  List := TStringList.Create;
{$IFDEF WINDOWS}
  Reg := TRegistry.Create(KEY_READ);
  Names := TStringList.Create;
  try
    Reg.RootKey := HKEY_LOCAL_MACHINE;
    if Reg.OpenKeyReadOnly('HARDWARE\DEVICEMAP\SERIALCOMM') then
    begin
      Reg.GetValueNames(Names);
      for N in Names do
        List.Add(Reg.ReadString(N));
    end;
  finally
    Names.Free;
    Reg.Free;
  end;
{$ELSE}
  for Pattern in ['/dev/ttyACM*', '/dev/ttyUSB*'] do
    if FindFirst(Pattern, faAnyFile and not faDirectory, SR) = 0 then
    begin
      repeat
        List.Add('/dev/' + SR.Name);
      until FindNext(SR) <> 0;
      FindClose(SR);
    end;
{$ENDIF}
  // 番号順に並べる
  List.CustomSort(@ComparePorts);
  Ports.Assign(List);
  List.Free;
end;

{ Windowsのデバイス情報から、名前に TH-D75 を含むUSBシリアルのポート名を探す。
  ポートは開かないので、無線機には何も送らない。 }
function FindRadioPort(Ports: TStrings): string;
{$IFDEF WINDOWS}
const
  UsbKey = 'SYSTEM\CurrentControlSet\Enum\USB';
var
  Reg: TRegistry;
  Ids, Insts: TStringList;
  Id, Inst, Name, Port: string;
begin
  Result := '';
  Reg := TRegistry.Create(KEY_READ);
  Ids := TStringList.Create;
  Insts := TStringList.Create;
  try
    Reg.RootKey := HKEY_LOCAL_MACHINE;
    if not Reg.OpenKeyReadOnly(UsbKey) then
      Exit;
    Reg.GetKeyNames(Ids);
    Reg.CloseKey;
    for Id in Ids do
    begin
      if not Reg.OpenKeyReadOnly(UsbKey + '\' + Id) then
        Continue;
      Reg.GetKeyNames(Insts);
      Reg.CloseKey;
      for Inst in Insts do
      begin
        Name := '';
        if Reg.OpenKeyReadOnly(UsbKey + '\' + Id + '\' + Inst) then
        begin
          if Reg.ValueExists('FriendlyName') then
            Name := Reg.ReadString('FriendlyName');
          Reg.CloseKey;
        end;
        if Pos('TH-D75', UpperCase(Name)) = 0 then
          Continue;
        Port := '';
        if Reg.OpenKeyReadOnly(UsbKey + '\' + Id + '\' + Inst + '\Device Parameters') then
        begin
          if Reg.ValueExists('PortName') then
            Port := Reg.ReadString('PortName');
          Reg.CloseKey;
        end;
        // 今つながっているポート（一覧にあるもの）だけを採る
        if (Port <> '') and (Ports.IndexOf(Port) >= 0) then
          Exit(Port);
      end;
    end;
  finally
    Insts.Free;
    Ids.Free;
    Reg.Free;
  end;
end;
{$ELSE}
var
  SR: TSearchRec;
  Target: string;
begin
  // udevが作る /dev/serial/by-id/ の名前に機種名が入る
  Result := '';
  if FindFirst('/dev/serial/by-id/*', faAnyFile, SR) = 0 then
  begin
    repeat
      if Pos('TH-D75', UpperCase(SR.Name)) > 0 then
      begin
        Target := fpReadLink('/dev/serial/by-id/' + SR.Name);
        if Target <> '' then
          Result := ExpandFileName('/dev/serial/by-id/' + Target)
        else
          Result := '/dev/serial/by-id/' + SR.Name;
        Break;
      end;
    until FindNext(SR) <> 0;
    FindClose(SR);
  end;
end;
{$ENDIF}

{ 1秒以内に指定バンドのFQ応答を待つ。他のコマンドや他バンドの応答は読み捨てる。
  '?'や'N'は以前のコマンドへの遅れた応答のこともあるので、すぐには失敗とせず、
  期限までにFQ応答が来なかったときだけ拒否として報告する。 }
function ReadFrequency(Port: TSerialHandle; Band: Integer; out Hz: Int64): string;
var
  Buffer, Line: string;
  B: Byte;
  Deadline: QWord;
  P: Integer;
  Rejected: Boolean;
begin
  Buffer := '';
  Rejected := False;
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
          Rejected := True;
        if ParseFQ(Line, Band, Hz) then
          Exit('');
        P := Pos(#13, Buffer);
      end;
    end;
  end;
  if Rejected then
    Result := '無線機がコマンドを拒否しました'
  else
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

{ TH-D75のステップ番号（SFの2番目の値）とHz。8.33 kHzは8333 Hzとして扱う。 }
const
  StepTable: array[0..11] of Int64 = (5000, 6250, 8333, 9000, 10000, 12500, 15000,
    20000, 25000, 30000, 50000, 100000);
  { FINEモード（Bバンドのみ、AM/LSB/USB/CW）のステップ。FSの番号順。 }
  FineTable: array[0..3] of Int64 = (20, 100, 500, 1000);

{ コマンドを送り、Prefixで始まる応答の残りを返す。拒否（N、?）やタイムアウトなら空。 }
function Ask(Port: TSerialHandle; const Command, Prefix: string): string;
var
  Line: string;
  B: Byte;
  Deadline: QWord;
begin
  Result := '';
  SerFlushInput(Port);
  if not WriteText(Port, Command + #13) then
    Exit;
  Line := '';
  Deadline := GetTickCount64 + 1000;
  while GetTickCount64 < Deadline do
    if SerReadTimeout(Port, B, 100) = 1 then
    begin
      if B <> 13 then
      begin
        Line := Line + Chr(B);
        Continue;
      end;
      if Copy(Line, 1, Length(Prefix)) = Prefix then
        Exit(Copy(Line, Length(Prefix) + 1, MaxInt));
      if (Line = 'N') or (Line = '?') then
        Exit;
      Line := '';
    end;
end;

function QueryStep(Port: TSerialHandle; Band: Integer): Int64;
var
  N: Integer;
begin
  Result := -1;
  // FINEモードがオンならFINEステップ、オフなら通常のステップ
  if (Band = 1) and (Ask(Port, 'FT', 'FT ') = '1') then
  begin
    N := StrToIntDef(Ask(Port, 'FS', 'FS '), -1);
    if (N >= 0) and (N <= High(FineTable)) then
      Result := FineTable[N];
    Exit;
  end;
  N := StrToIntDef('$' + Ask(Port, Format('SF %d', [Band]), Format('SF %d,', [Band])), -1);
  if (N >= 0) and (N <= High(StepTable)) then
    Result := StepTable[N];
end;

function SetStep(Port: TSerialHandle; Band: Integer; StepHz: Int64): Int64;
var
  I: Integer;
begin
  for I := 0 to High(FineTable) do
    if (Band = 1) and (FineTable[I] = StepHz) then
    begin
      // FINEモードにしてからFINEステップを選ぶ（FMなどでは拒否される）
      if Ask(Port, 'FT 1', 'FT ') = '1' then
        Ask(Port, Format('FS %d', [I]), 'FS ');
      Exit(QueryStep(Port, Band));
    end;
  for I := 0 to High(StepTable) do
    if StepTable[I] = StepHz then
    begin
      if Band = 1 then
        Ask(Port, 'FT 0', 'FT ');
      Ask(Port, Format('SF %d,%X', [Band, I]), Format('SF %d,', [Band]));
      Break;
    end;
  Result := QueryStep(Port, Band);
end;

function QueryMode(Port: TSerialHandle; Band: Integer): Integer;
begin
  Result := StrToIntDef(Ask(Port, Format('MD %d', [Band]), Format('MD %d,', [Band])), -1);
end;

function SetMode(Port: TSerialHandle; Band, Mode: Integer): Integer;
begin
  Ask(Port, Format('MD %d,%d', [Band, Mode]), Format('MD %d,', [Band]));
  Result := QueryMode(Port, Band);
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
  FStepHz := QueryStep(FPort, FBand);
  Synchronize(@NotifyFrequency);
  // 無線機は自分のステップの刻みに合わせるので、設定値と違っても誤りではない
  if (FSetHz >= 0) and (FSetHz <> Hz) then
    Exit(Format('無線機のステップに合わせて %.6f MHz になりました', [Hz / 1e6]));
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
    FOnFrequency(FBand, FHz, FStepHz);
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
