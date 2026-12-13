"""One local debug target per invocation. JSON lines on stdin/stdout."""
import base64
import json
import os
import pathlib
import queue
import socket
import shutil
import subprocess
import sys
import threading
import time
import urllib.parse
import xml.etree.ElementTree as ET

root = pathlib.Path.cwd().resolve()
tools = pathlib.Path.home() / ".local/share/CorvusIDE/debug"
commands = queue.Queue()
stopping = threading.Event()
proc = None
conn = None


def emit(**event):
    print(json.dumps(event), flush=True)


def control():
    for line in sys.stdin.buffer.raw:
        cmd = json.loads(line)
        if cmd == "stop":
            break
        commands.put(cmd)
    stopping.set()
    commands.put("stop")
    if conn:
        try:
            conn.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass


def start(args, listener, env=None):
    global proc, conn
    proc = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, env=env)
    def output():
        for data in iter(lambda: proc.stdout.readline(4096), b""):
            emit(output=data.decode("utf8", "replace").rstrip())
    threading.Thread(target=output, daemon=True).start()
    listener.settimeout(.2)
    deadline = time.monotonic() + 15
    while not stopping.is_set():
        try:
            conn, _ = listener.accept()
            return conn.makefile("rb")
        except socket.timeout:
            if proc.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("Нет подключения отладчика. Проверьте Delve или Xdebug.")
    raise EOFError()


def location(path, line, name):
    real = pathlib.Path(path).resolve()
    return dict(path=real.relative_to(root).as_posix() if real.is_relative_to(root) else "",
                line=max(1, int(line)), name=str(name)[:160])


def run_go(target, points, listener, port):
    dlv = shutil.which("dlv") or str(tools / "dlv")
    stream = start([dlv, "dap", "--client-addr", "127.0.0.1:%d" % port], listener)
    seq = 0
    stops = []

    def request(command, **args):
        nonlocal seq
        seq += 1
        data = json.dumps(dict(seq=seq, type="request", command=command, arguments=args)).encode()
        conn.sendall(b"Content-Length: %d\r\n\r\n" % len(data) + data)
        while True:
            header = stream.readline()
            if not header:
                raise EOFError()
            size = int(header.split(b":", 1)[1])
            while stream.readline().strip():
                pass
            msg = json.loads(stream.read(size))
            body = msg.get("body") or {}
            event = msg.get("event")
            if event == "stopped":
                stops.append(body)
            elif event == "output":
                emit(output=body.get("output", "")[:4096])
            elif event in ("terminated", "exited"):
                raise EOFError()
            elif msg.get("request_seq") == seq:
                if not msg.get("success"):
                    raise RuntimeError(str(body.get("error", {}).get("format") or msg.get("message")))
                return body

    request("initialize", adapterID="go", linesStartAt1=True, columnsStartAt1=True, pathFormat="path")
    request("launch", mode="test" if target.name.endswith("_test.go") else "debug",
            program=str(target.parent), cwd=str(target.parent), stopOnEntry=not points)
    for path, lines in points.items():
        result = request("setBreakpoints", source={"path": path},
                         breakpoints=[dict(line=n) for n in lines])
        for bp in result.get("breakpoints", []):
            if not bp.get("verified"):
                emit(output=bp.get("message", "Точка останова не подтверждена"))
    request("configurationDone")
    while not stopping.is_set():
        if not stops:
            # Wait for the next event without polling the target.
            while not stops:
                header = stream.readline()
                if not header:
                    return
                size = int(header.split(b":", 1)[1])
                while stream.readline().strip():
                    pass
                msg = json.loads(stream.read(size))
                if msg.get("event") == "stopped":
                    stops.append(msg["body"])
                elif msg.get("event") == "output":
                    emit(output=msg["body"]["output"][:4096])
                elif msg.get("event") in ("terminated", "exited"):
                    return
        stop = stops.pop(0)
        tid = stop.get("threadId") or request("threads")["threads"][0]["id"]
        frames = request("stackTrace", threadId=tid, levels=24).get("stackFrames", [])
        stack = [location((f.get("source") or {}).get("path") or os.devnull, f["line"], f["name"]) for f in frames]
        variables = []
        if frames:
            for scope in request("scopes", frameId=frames[0]["id"]).get("scopes", []):
                if scope.get("expensive"):
                    continue
                for var in request("variables", variablesReference=scope["variablesReference"]).get("variables", [])[:80]:
                    variables.append(f'{var["name"]} = {var["value"][:300]}')
        emit(stack=stack, variables=variables, state="Пауза")
        cmd = commands.get()
        if cmd == "stop":
            return
        emit(state="Выполнение")
        request(cmd, threadId=tid)


def run_php(target, points, listener, port):
    env = dict(os.environ, XDEBUG_MODE="debug")
    php = shutil.which("php")
    runtime = [php] if php else []
    fallback = tools / "php85/usr"
    if not php or subprocess.run([php, "--ri", "xdebug"], capture_output=True, timeout=5).returncode:
        if not (fallback / "bin/php8.5").exists():
            raise RuntimeError("Для отладки PHP требуется Xdebug 3")
        emit(output="Отладка через отдельный PHP 8.5 CLI с Xdebug")
        env["LD_LIBRARY_PATH"] = str(fallback / "lib/x86_64-linux-gnu")
        runtime = [str(fallback / "bin/php8.5"), "-n",
                   "-dzend_extension=" + str(fallback / "lib/php/20250925/xdebug.so")]
    stream = start(runtime + ["-dxdebug.start_with_request=yes", "-dxdebug.client_host=127.0.0.1",
                    "-dxdebug.client_port=%d" % port, "-dxdebug.discover_client_host=0", str(target)],
                   listener, env)
    seq = 0
    def request(command="", args=""):
        nonlocal seq
        if command:
            seq += 1
            conn.sendall(f"{command} -i {seq} {args}".rstrip().encode()+b"\0")
        size = bytearray()
        while True:
            ch = stream.read(1)
            if not ch:
                raise EOFError()
            if ch == b"\0":
                break
            size.extend(ch)
        response = ET.fromstring(stream.read(int(size)))
        stream.read(1)
        error = response.find("{*}error")
        if error is not None:
            raise RuntimeError("".join(error.itertext()))
        return response

    request()
    for path, lines in points.items():
        for line in lines:
            request("breakpoint_set", f"-t line -f {pathlib.Path(path).as_uri()} -n {line}")
    action = "run" if points else "step_into"
    while not stopping.is_set():
        if request(action).get("status") != "break":
            return
        stack = []
        for f in request("stack_get").findall("{*}stack"):
            path = urllib.parse.unquote(urllib.parse.urlparse(f.get("filename")).path)
            if os.name == "nt":
                path = path.lstrip("/")
            stack.append(location(path, f.get("lineno"), f.get("where")))
        variables = []
        for var in request("context_get", "-c 0").findall("{*}property")[:80]:
            value = var.text or ""
            if var.get("encoding") == "base64":
                value = base64.b64decode(value).decode("utf8","replace")
            variables.append(f'{var.get("name")} = {value[:300] or var.get("type")}')
        emit(stack=stack, variables=variables, state="Пауза")
        cmd = commands.get()
        if cmd == "stop":
            return
        emit(state="Выполнение")
        action = {"continue":"run", "next":"step_over", "stepIn":"step_into", "stepOut":"step_out"}[cmd]


def main():
    config = json.loads(sys.stdin.readline())
    threading.Thread(target=control, daemon=True).start()
    target = (root / config["path"]).resolve()
    if not target.is_file() or not target.is_relative_to(root):
        raise ValueError("Откройте исходный файл проекта")
    points = {}
    for rel, line in config["points"]:
        path = (root / rel).resolve()
        if path.is_relative_to(root) and path.suffix == target.suffix:
            points.setdefault(str(path), []).append(line)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        emit(state="Запуск")
        driver = run_go if target.suffix == ".go" else run_php
        driver(target, points, listener, listener.getsockname()[1])


try:
    main()
except EOFError:
    pass
except Exception as error:
    if not stopping.is_set():
        emit(output=str(error))
finally:
    if conn:
        conn.close()
    if proc:
        try:
            proc.wait(timeout=.75)
        except subprocess.TimeoutExpired:
            proc.terminate()
            try:
                proc.wait(timeout=1)
            except subprocess.TimeoutExpired:
                proc.kill()
    emit(state="Завершено", done=True)
