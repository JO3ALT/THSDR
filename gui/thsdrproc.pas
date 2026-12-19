unit thsdrproc;

{ 信号処理部 thsdr をGUIの子プロセスとして起動・停止する。
  標準入出力はパイプでつなぎ、標準入力からは thsdr のキーボード入力と同じコマンドを送れる。
  標準出力は溜まると thsdr が止まるので、ReadLines を定期的に呼んで読み出すこと。 }

{$mode objfpc}{$H+}

interface

uses
  Classes, SysUtils, Process;

type
  TThsdrProcess = class
  private
    FProcess: TProcess;
    FPending: string;  // 改行待ちの出力
  public
    destructor Destroy; override;
    { thsdr の実行ファイルを探す。見つからなければ空文字列。 }
    class function FindExe: string;
    { 実行ファイルを探す（Subはtarget/releaseの下の相対パス。例: 'examples\spectrum.exe'） }
    class function FindTarget(const Sub: string): string;
    function Start(const Exe: string; const Args: array of string; out Err: string): Boolean;
    { EXITを送って終了を待ち、終わらなければ強制終了する。 }
    procedure Stop;
    function Running: Boolean;
    function ExitCode: Integer;
    { 標準入力にコマンドを1行送る }
    function SendLine(const Line: string): Boolean;
    { 前回から増えた出力を行単位で返す }
    procedure ReadLines(Lines: TStrings);
  end;

implementation

const
  {$IFDEF WINDOWS}
  ExeName = 'thsdr.exe';
  {$ELSE}
  ExeName = 'thsdr';
  {$ENDIF}

destructor TThsdrProcess.Destroy;
begin
  Stop;
  inherited Destroy;
end;

class function TThsdrProcess.FindTarget(const Sub: string): string;
var
  Base, C: string;
begin
  Base := ExtractFilePath(ParamStr(0));
  for C in [Base + '..' + PathDelim + 'target' + PathDelim + 'release' + PathDelim + Sub,
            Base + '..' + PathDelim + 'target' + PathDelim + 'debug' + PathDelim + Sub,
            Base + ExtractFileName(Sub)] do
    if FileExists(C) then
      Exit(ExpandFileName(C));
  Result := '';
end;

class function TThsdrProcess.FindExe: string;
var
  Base: string;
  Candidates: array[0..3] of string;
  C: string;
begin
  // GUIと同じフォルダ、またはリポジトリの target/release（GUIは gui/ の下にある）
  Base := ExtractFilePath(ParamStr(0));
  Candidates[0] := Base + ExeName;
  Candidates[1] := Base + '..' + PathDelim + 'target' + PathDelim + 'release' + PathDelim + ExeName;
  Candidates[2] := Base + '..' + PathDelim + 'target' + PathDelim + 'debug' + PathDelim + ExeName;
  Candidates[3] := '';
  for C in Candidates do
    if (C <> '') and FileExists(C) then
      Exit(ExpandFileName(C));
  Result := '';
end;

function TThsdrProcess.Start(const Exe: string; const Args: array of string;
  out Err: string): Boolean;
var
  A: string;
begin
  Result := False;
  Err := '';
  if Running then
    Exit(True);
  FreeAndNil(FProcess);
  FPending := '';
  FProcess := TProcess.Create(nil);
  FProcess.Executable := Exe;
  for A in Args do
    FProcess.Parameters.Add(A);
  // 作業フォルダは実行ファイルのフォルダにする
  FProcess.CurrentDirectory := ExtractFilePath(Exe);
  FProcess.Options := [poUsePipes, poStderrToOutPut, poNoConsole];
  FProcess.ShowWindow := swoHIDE;
  try
    FProcess.Execute;
  except
    on E: Exception do
    begin
      Err := E.Message;
      FreeAndNil(FProcess);
      Exit;
    end;
  end;
  Result := True;
end;

procedure TThsdrProcess.Stop;
var
  Deadline: QWord;
begin
  if not Assigned(FProcess) then
    Exit;
  if FProcess.Running then
  begin
    SendLine('EXIT');
    Deadline := GetTickCount64 + 1500;
    while FProcess.Running and (GetTickCount64 < Deadline) do
    begin
      // 出力が詰まって終われないことがないよう読み捨てる
      while FProcess.Output.NumBytesAvailable > 0 do
        FProcess.Output.ReadByte;
      Sleep(20);
    end;
    if FProcess.Running then
      FProcess.Terminate(1);
  end;
  FreeAndNil(FProcess);
end;

function TThsdrProcess.Running: Boolean;
begin
  Result := Assigned(FProcess) and FProcess.Running;
end;

function TThsdrProcess.ExitCode: Integer;
begin
  if Assigned(FProcess) then
    Result := FProcess.ExitStatus
  else
    Result := 0;
end;

function TThsdrProcess.SendLine(const Line: string): Boolean;
var
  S: string;
begin
  Result := False;
  if not Running then
    Exit;
  S := Line + LineEnding;
  try
    FProcess.Input.WriteBuffer(S[1], Length(S));
    Result := True;
  except
    Result := False;
  end;
end;

procedure TThsdrProcess.ReadLines(Lines: TStrings);
var
  Buf: array[0..4095] of Char;
  N, P: Integer;
  Line: string;
begin
  if not Assigned(FProcess) then
    Exit;
  while FProcess.Output.NumBytesAvailable > 0 do
  begin
    N := FProcess.Output.Read(Buf, SizeOf(Buf));
    if N <= 0 then
      Break;
    SetString(Line, PChar(@Buf[0]), N);
    FPending := FPending + Line;
  end;
  P := Pos(#10, FPending);
  while P > 0 do
  begin
    Line := TrimRight(Copy(FPending, 1, P - 1));  // CRも落とす
    Delete(FPending, 1, P);
    if Line <> '' then
      Lines.Add(Line);
    P := Pos(#10, FPending);
  end;
end;

end.
