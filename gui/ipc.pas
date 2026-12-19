unit ipc;

{ thsdr・スペクトラム表示との名前付きパイプ通信
  Rust側の interprocess 1.x（LocalSocket）と互換にする。
    Linux   : 名前をパスとするUnixドメインソケット（例: /tmp/thsdr_cmd）
    Windows : 名前付きパイプ \\.\pipe\<名前>（例: \\.\pipe\/tmp/thsdr_cmd） }

{$mode objfpc}{$H+}

interface

uses
  Classes, SysUtils
  {$IFDEF UNIX}, BaseUnix, Sockets{$ENDIF}
  {$IFDEF WINDOWS}, Windows{$ENDIF};

const
  CommandPipe = '/tmp/thsdr_cmd';   // GUI → thsdr：信号処理コマンド（1行）
  RssiPipe = '/tmp/rssi';           // thsdr → GUI：RSSI（f32）
  FreqPipe = '/tmp/thsdr_freq';     // GUI → スペクトラム表示：設定周波数（Hz、1行）

type
  TDataEvent = procedure(const Data: TBytes) of object;
  TMessageEvent = procedure(const Msg: string) of object;

  { 名前付きパイプで待ち受け、接続ごとに受け取ったデータ全体を通知する。
    thsdrは1回の書き込みごとに接続し直す。通知はメインスレッドで行う。 }
  TPipeListener = class(TThread)
  private
    FName: string;
    FData: TBytes;
    FMsg: string;
    FOnData: TDataEvent;
    FOnError: TMessageEvent;
    procedure NotifyData;
    procedure NotifyError;
    procedure Fail(const Msg: string);
  protected
    procedure Execute; override;
  public
    constructor Create(const Name: string; OnData: TDataEvent; OnError: TMessageEvent);
    { 待ち受けを止めてスレッドの終了を待つ }
    procedure Shutdown;
  end;

{ 接続して文字列を書き込み、切断する。失敗時は Err に理由を返す。 }
function SendText(const Name, Text: string; out Err: string): Boolean;

implementation

{$IFDEF WINDOWS}
const
  PIPE_UNLIMITED_INSTANCES = 255;  // FPCのWindowsユニットに未定義
{$ENDIF}

{$IFDEF UNIX}
{ Unixドメインソケットのアドレス（パス名）を作る }
procedure MakeAddr(const Name: string; out Addr: TUnixSockAddr; out Len: LongInt);
begin
  FillChar(Addr, SizeOf(Addr), 0);
  Addr.family := AF_UNIX;
  StrPLCopy(Addr.path, Name, SizeOf(Addr.path) - 1);
  Len := SizeOf(Addr.family) + Length(Name) + 1;
end;
{$ENDIF}

{$IFDEF WINDOWS}
function PipePath(const Name: string): string;
begin
  Result := '\\.\pipe\' + Name;
end;
{$ENDIF}

function SendText(const Name, Text: string; out Err: string): Boolean;
{$IFDEF UNIX}
var
  Sock: cint;
  Addr: TUnixSockAddr;
  Len: LongInt;
begin
  Result := False;
  Err := '';
  Sock := fpSocket(AF_UNIX, SOCK_STREAM, 0);
  if Sock < 0 then
  begin
    Err := 'ソケットを作成できません';
    Exit;
  end;
  try
    MakeAddr(Name, Addr, Len);
    if fpConnect(Sock, @Addr, Len) <> 0 then
    begin
      Err := Name + ' に接続できません';
      Exit;
    end;
    if (Text <> '') and (fpSend(Sock, @Text[1], Length(Text), 0) <> Length(Text)) then
    begin
      Err := Name + ' への書き込みに失敗しました';
      Exit;
    end;
    Result := True;
  finally
    CloseSocket(Sock);
  end;
end;
{$ENDIF}
{$IFDEF WINDOWS}
var
  H: THandle;
  Written: DWORD;
  Path: string;
begin
  Result := False;
  Err := '';
  Path := PipePath(Name);
  H := CreateFileA(PChar(Path), GENERIC_WRITE, 0, nil, OPEN_EXISTING, 0, 0);
  if (H = INVALID_HANDLE_VALUE) and (GetLastError = ERROR_PIPE_BUSY) then
  begin
    // 相手が次の接続を受け付けるまで少し待つ
    if WaitNamedPipeA(PChar(Path), 500) then
      H := CreateFileA(PChar(Path), GENERIC_WRITE, 0, nil, OPEN_EXISTING, 0, 0);
  end;
  if H = INVALID_HANDLE_VALUE then
  begin
    Err := Path + ' に接続できません';
    Exit;
  end;
  try
    if (Text <> '') and (not WriteFile(H, Text[1], Length(Text), Written, nil) or
      (Integer(Written) <> Length(Text))) then
    begin
      Err := Path + ' への書き込みに失敗しました';
      Exit;
    end;
    Result := True;
  finally
    CloseHandle(H);
  end;
end;
{$ENDIF}

{ TPipeListener }

constructor TPipeListener.Create(const Name: string; OnData: TDataEvent;
  OnError: TMessageEvent);
begin
  FName := Name;
  FOnData := OnData;
  FOnError := OnError;
  FreeOnTerminate := False;
  inherited Create(False);
end;

procedure TPipeListener.NotifyData;
begin
  if Assigned(FOnData) then
    FOnData(FData);
end;

procedure TPipeListener.NotifyError;
begin
  if Assigned(FOnError) then
    FOnError(FMsg);
end;

procedure TPipeListener.Fail(const Msg: string);
begin
  FMsg := Msg;
  Synchronize(@NotifyError);
end;

{$IFDEF UNIX}
procedure TPipeListener.Execute;
var
  Server, Client: cint;
  Addr: TUnixSockAddr;
  Len: LongInt;
  FDs: TFDSet;
  TV: TTimeVal;
  Buf: array[0..4095] of Byte;
  N, Old: Integer;
begin
  FpUnlink(PChar(FName));  // 前回の残りを削除
  Server := fpSocket(AF_UNIX, SOCK_STREAM, 0);
  if Server < 0 then
  begin
    Fail('ソケットを作成できません');
    Exit;
  end;
  try
    MakeAddr(FName, Addr, Len);
    if (fpBind(Server, @Addr, Len) <> 0) or (fpListen(Server, 8) <> 0) then
    begin
      Fail(FName + ' で待ち受けできません');
      Exit;
    end;
    while not Terminated do
    begin
      // 終了要求を確認できるよう、200 msごとに待ち受けを抜ける
      fpFD_ZERO(FDs);
      fpFD_SET(Server, FDs);
      TV.tv_sec := 0;
      TV.tv_usec := 200000;
      if fpSelect(Server + 1, @FDs, nil, nil, @TV) <= 0 then
        Continue;
      Client := fpAccept(Server, nil, nil);
      if Client < 0 then
        Continue;
      SetLength(FData, 0);
      repeat
        N := fpRecv(Client, @Buf[0], SizeOf(Buf), 0);
        if N > 0 then
        begin
          Old := Length(FData);
          SetLength(FData, Old + N);
          Move(Buf[0], FData[Old], N);
        end;
      until (N <= 0) or (Length(FData) > 1 shl 20);
      CloseSocket(Client);
      if Length(FData) > 0 then
        Synchronize(@NotifyData);
    end;
  finally
    CloseSocket(Server);
    FpUnlink(PChar(FName));
  end;
end;

procedure TPipeListener.Shutdown;
begin
  Terminate;
  WaitFor;
end;
{$ENDIF}

{$IFDEF WINDOWS}
procedure TPipeListener.Execute;
var
  H: THandle;
  Buf: array[0..4095] of Byte;
  N: DWORD;
  Old: Integer;
  Path: string;
begin
  Path := PipePath(FName);
  while not Terminated do
  begin
    H := CreateNamedPipeA(PChar(Path), PIPE_ACCESS_DUPLEX,
      PIPE_TYPE_BYTE or PIPE_READMODE_BYTE or PIPE_WAIT,
      PIPE_UNLIMITED_INSTANCES, 4096, 4096, 0, nil);
    if H = INVALID_HANDLE_VALUE then
    begin
      Fail(Path + ' で待ち受けできません');
      Exit;
    end;
    try
      // 接続を待つ（Shutdownは自分で接続してここを抜けさせる）
      if not ConnectNamedPipe(H, nil) and (GetLastError <> ERROR_PIPE_CONNECTED) then
        Continue;
      if Terminated then
        Break;
      SetLength(FData, 0);
      while ReadFile(H, Buf[0], SizeOf(Buf), N, nil) and (N > 0) do
      begin
        Old := Length(FData);
        SetLength(FData, Old + Integer(N));
        Move(Buf[0], FData[Old], N);
        if Length(FData) > 1 shl 20 then
          Break;
      end;
      DisconnectNamedPipe(H);
      if Length(FData) > 0 then
        Synchronize(@NotifyData);
    finally
      CloseHandle(H);
    end;
  end;
end;

procedure TPipeListener.Shutdown;
var
  Err: string;
begin
  Terminate;
  SendText(FName, '', Err);  // ConnectNamedPipeの待ちを解除する
  WaitFor;
end;
{$ENDIF}

end.
