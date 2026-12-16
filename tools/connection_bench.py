"""Compare browser downloads from Cloudflare's public speed-test endpoint.

Only downloads are measured. A private loopback origin serves the same page
to each browser, then receives the byte counts and wall times. All transfers
use no HTTP caching or credentials. The automatic runs start in new profiles.
Use --desktop chrome|ferrum to open the printed URL manually. No user data
or connection metadata is collected. Each run fetches 15 MB plus a warm-up.
"""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import secrets
from statistics import median
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
SIZES = [4096, 4096, 4096, 5_000_000, 5_000_000, 5_000_000]
PAGE = """<!doctype html><html lang="ru"><meta charset=utf-8>
<link rel=icon href="data:,"><title>Скорость загрузки</title>
<style>
*{box-sizing:border-box}
body{background:#101114;color:#f6f7f9;margin:0;font:16px/24px "Segoe UI",Arial,sans-serif}
main{max-width:820px;padding:50px 28px;margin:auto}
.tag{color:#ff859d;font-weight:600;letter-spacing:1px}
h1{font-size:32px;line-height:40px;margin:10px 0}
p{margin:8px 0 22px;color:#bec4d0}
.metric{font:700 66px/86px "Segoe UI",Arial,sans-serif;margin:8px 0}
.unit{font-size:24px;letter-spacing:0;color:#dadee6;margin-left:12px}
#rows{border-radius:16px;overflow:hidden;background:#1d1f24;border:1px solid #41444d}
.row{display:flex;align-items:center;justify-content:space-between;padding:15px 20px}
.row+.row{border-top:1px solid #363a44}
.row span{width:27%;text-align:right}
.row span:first-child{text-align:left;width:19%}
.label{color:#b8bfce;font-size:14px}
strong{color:#9ae2c7}
footer{color:#aeb6c6;font-size:14px;line-height:21px;margin-top:18px}
@media(max-width:580px){main{padding:28px 10px}.row{padding:10px 6px;font-size:13px}.metric{font-size:44px}}
</style>
<main><div class="tag">__ENGINE__ &nbsp; / &nbsp; HTTPS</div><h1>Скорость загрузки</h1>
<p>speed.cloudflare.com &nbsp; · &nbsp; Один поток &nbsp; · &nbsp; Без кэша</p>
<div class="metric"><span id="speed">—</span><span class="unit">Мбит/с</span></div>
<p id="log">Устанавливаем соединение…</p>
<div id="rows"><div class="row label"><span>Объём</span><span>Заголовки</span><span>Вся загрузка</span><span>Скорость</span></div></div>
<footer>Сначала загружаются три файла по 4 КиБ для прогрева соединения.
В таблице показаны последующие загрузки по 5 МБ. Время измеряется от начала запроса до чтения последнего байта.</footer></main>
<img hidden src="hold" alt="">
<script>
(async function() {
  const samples=[],speeds=[];
  const log=document.getElementById('log');
  function fmt(n) {return n.toFixed(1).replace('.',',')}
  for(const bytes of __SIZES__){
    if(bytes>4096) log.textContent='Загрузка '+(speeds.length+1)+' из 3';
    const url='https://speed.cloudflare.com/__down?bytes='+bytes;
    const start=performance.now();
    try{
      const response=await fetch(url, {credentials:'omit',cache:'no-store'});
      const head=performance.now();
      const body=await response.arrayBuffer();
      const end=performance.now();
      samples.push([response.status,body.byteLength,head-start,end-start]);
      if(response.status!==200 || bytes!==body.byteLength) break;
      if(bytes>4096) {
        const rate=bytes*.008/(end-start);
        speeds.push(rate);
        const row=document.createElement('div');
        row.className='row';
        row.innerHTML='<span>5 МБ</span><span>'+fmt(head-start)+' мс</span><span>'+fmt(end-start)+' мс</span><span><strong>'+fmt(rate)+'</strong> Мбит/с</span>';
        document.getElementById('rows').appendChild(row);
      }
    }catch(e){samples.push([0,0,0,performance.now()-start]);break}
  }
  if(speeds.length===3){
    speeds.sort((a,b)=>a-b);
    document.getElementById('speed').textContent=fmt(speeds[1]);
    log.textContent='Медиана трёх загрузок';
    document.title=fmt(speeds[1])+' Мбит/с — Скорость загрузки';
  } else log.textContent='Не удалось получить все файлы';
  await fetch('done',{method:'POST',body:JSON.stringify(samples)});
})();
</script></html>""".replace("__SIZES__", json.dumps(SIZES)).encode()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, code, data=b""):
        self.send_response(code)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == self.server.prefix:
            return self.reply(200, PAGE.replace(b"__ENGINE__", self.server.engine.upper().encode()))
        if self.path == self.server.prefix + "hold":
            # Keep --dump-dom alive until the foreground workload finishes.
            self.server.done.wait(self.server.seconds)
            return self.reply(204)
        self.reply(404)

    def do_POST(self):
        if self.path != self.server.prefix + "done":
            return self.reply(404)
        try:
            n = int(self.headers.get("Content-Length", 0))
            if not 0 < n < 4096:
                raise ValueError("invalid size")
            self.server.samples = json.loads(self.rfile.read(n))
        except ValueError:
            return self.reply(400)
        self.reply(204)
        self.server.done.set()


def measurements(samples):
    if not isinstance(samples, list) or len(samples) != len(SIZES):
        raise ValueError("incomplete transfer series")
    result = []
    for expected, row in zip(SIZES, samples):
        if not isinstance(row, list) or len(row) != 4 or not all(
            type(x) in (int, float) and math.isfinite(x) for x in row
        ):
            raise ValueError("invalid measurement")
        status, count, headers, elapsed = row
        if status != 200 or count != expected or not 0 <= headers <= elapsed or elapsed == 0:
            raise ValueError(f"incomplete download (status {status}, {count} of {expected} bytes)")
        result.append({"bytes": count, "headers_ms": round(headers, 2), "total_ms": round(elapsed, 2),
                       "mbps": round(count * .008 / elapsed, 3),
                       "body_mbps": round(count * .008 / (elapsed - headers), 3) if elapsed > headers else None})
    return result


def run(engine, options):
    env = {k: v for k, v in os.environ.items() if not k.startswith("FERRUM_PROBE_")}
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as host, tempfile.TemporaryDirectory() as tmp:
        host.prefix = "/" + secrets.token_hex(12) + "/"
        host.engine = engine
        host.done = threading.Event()
        host.seconds = options.seconds
        host.samples = None
        address = "http://127.0.0.1:%d%s" % (host.server_port, host.prefix)
        worker = threading.Thread(target=host.serve_forever, daemon=True)
        worker.start()
        try:
            if options.desktop:
                print(address, flush=True)
                if not host.done.wait(options.seconds):
                    raise ValueError("browser never finished the desktop run")
                return measurements(host.samples)
            if engine == "chrome":
                cmd = [str(options.chrome.resolve()), "--headless", "--no-first-run",
                       "--disable-sync", "--no-default-browser-check", "--disable-background-networking",
                       "--disable-extensions", "--user-data-dir=" + str(Path(tmp) / "profile"),
                       f"--timeout={options.seconds * 1000}", "--dump-dom", address]
            else:
                cmd = [str(options.probe.resolve()), address, str(options.seconds), "1", "800", "600"]
            child = subprocess.Popen(cmd, env=env, cwd=tmp, stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL)
            try:
                if host.done.wait(options.seconds + 2):
                    print(engine, json.dumps(host.samples), flush=True)
                child.wait(timeout=options.seconds + 10)
                if child.returncode:
                    raise RuntimeError(f"{engine} exited with code {child.returncode}")
                return measurements(host.samples)
            finally:
                if child.poll() is None:
                    child.terminate()
                    child.wait(timeout=10)
        finally:
            host.done.set()
            host.shutdown()
            worker.join()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chrome", type=Path)
    parser.add_argument("--desktop", choices=["ferrum", "chrome"])
    parser.add_argument("--probe", type=Path, default=ROOT / "target/release/examples/page_probe.exe")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=2, choices=(1, 2, 3))
    parser.add_argument("--seconds", type=int, default=35)
    options = parser.parse_args()
    if not options.desktop and not options.chrome:
        parser.error("supply --chrome or choose --desktop")
    if not 10 <= options.seconds <= 180 or options.out.exists():
        parser.error("specify a new output file and a 10 to 180 second window")
    options.out.parent.mkdir(parents=True, exist_ok=True)
    rows = []
    for i in range(1 if options.desktop else options.rounds):
        order = ["chrome", "ferrum"] if i % 2 else ["ferrum", "chrome"]
        for name in ([options.desktop] if options.desktop else order):
            entry = {"engine": name, "round": i+1, "start_epoch": time.time()}
            try:
                entry["samples"] = run(name, options)
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as e:
                entry["error"] = str(e)
            rows.append(entry)
            print(json.dumps(entry), flush=True)
            options.out.write_text(json.dumps(rows, indent=2) + "\n", "utf-8")
    for name in ["ferrum", "chrome"]:
        data = [v for row in rows if row["engine"] == name for v in row.get("samples", []) if v["bytes"] >= 1_000_000]
        if data:
            print(name, "count", len(data), "median Mbit/s", median(v["mbps"] for v in data),
                  "median headers ms", median(v["headers_ms"] for v in data))
    return int(any("error" in row for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
