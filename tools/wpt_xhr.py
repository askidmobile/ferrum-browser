"""Loopback-only equivalents of the pinned xhr WPT response fixtures.

Only the fixed routes used in this suite are implemented. WPT server code is
not executed and redirect targets are restricted to this local test server.
"""
from email.parser import BytesParser
import json
import re
import time
from urllib.parse import parse_qsl


def field(value):
    if not re.fullmatch("[ -~]{0,4096}", value):
        raise ValueError("invalid test header")
    return value


def serve(h, path, query):
    args = parse_qsl(query, keep_blank_values=True, encoding="latin1")
    opt = dict(args)
    name = path.rsplit("/", 1)[-1]
    method = h.command
    preflight = method == "OPTIONS"
    origin = h.headers.get("Origin", "")
    local = {"http://" + addr for addr in h.server.hosts}
    if origin not in local | {"null", ""}:
        return h.send_error(403)
    length = h.headers.get("Content-Length", "0")
    if not re.fullmatch("[0-9]{1,8}", length) or int(length) > 8 << 20:
        return h.send_error(413)
    data = h.rfile.read(int(length))
    mime = field(h.headers.get("Content-Type", "NO"))
    acao = "Access-Control-Allow-Origin"
    acac = "Access-Control-Allow-Credentials"
    acam = "Access-Control-Allow-Methods"
    acah = "Access-Control-Allow-Headers"
    age = "Access-Control-Max-Age"
    cors = {acao: origin, acac: "true"}
    allowed = b"PASS: Cross-domain access allowed."
    echo = {
        "X-Request-Method": method, "X-Request-Query": field(query or "NO"),
        "X-Request-Content-Type": mime,
        "X-Request-Content-Length": h.headers.get("Content-Length", "NO")
    }
    text = "text/plain"

    if path in h.server.inputs and name.endswith(".asis"):
        # The pinned as-is files contain header lines only with LF endings.
        raw = h.server.inputs[path].replace(b"\r\n", b"\n").strip(b"\n")
        h.wfile.write(raw.replace(b"\n", b"\r\n") + b"\r\n\r\n")
        h.close_connection = True
        return
    if name == "top.txt" and "pipe" in opt:
        pipe = opt["pipe"]
        fixed = "header(Access-Control-Expose-Headers,*)|header(Test,X)|header(*,whoa)|"
        extra = fixed + r"header(Access-Control-Allow-Origin,*)|header(Access-Control-Expose-Headers,set-cookie\,*)"
        if pipe not in (extra, fixed + "header(Access-Control-Allow-Origin,*)",
                        fixed + f"header(Access-Control-Allow-Origin,{origin})|header(Access-Control-Allow-Credentials,true)"):
            return h.send_error(400)
        return h.reply(h.server.inputs[path], text, {
            **(cors if acac in pipe else {acao: "*"}),
            "Access-Control-Expose-Headers": "*, set-cookie,*" if pipe == extra else "*",
            "Test": "X", "*": "whoa", "Set-Cookie": "X",
        })
    if name in {"trickle.py", "content-in-chunks.py", "bad-chunk-encoding.py"}:
        return stream(h, name, args, opt)
    if name == "delay.py":
        time.sleep(min(20, max(0, float(opt.get("ms", 500)) / 1000)))
        return h.reply(b"TEST_DELAY", text, {acao: "*", acam: "YO"})
    if name == "status.py":
        return h.reply(opt.get("content", "").encode("latin1"), field(opt.get("type", "")),
                       {"X-Request-Method": method}, int(opt.get("code", 200)))
    if name == "echo-content-type.py":
        return h.reply(mime.encode(), text)
    if name == "echo-headers.py":
        return h.reply(h.headers.as_bytes(), text)
    if name == "form.py":
        msg = BytesParser().parsebytes(b"Content-Type: " + mime.encode() + b"\r\n\r\n" + data)
        fields = {part.get_param("name", header="content-disposition"): part.get_payload(decode=True)
                  for part in msg.walk() if part.get_content_disposition() == "form-data"}
        return h.reply(b"id:%s;value:%s;" % (fields.get("id", b""), fields.get("value", b"")), text)
    if name == "content.py":
        if "response_charset_label" in opt:
            text += ";charset=" + field(opt["response_charset_label"])
        if "content" in opt:
            data = opt["content"].encode("latin1")
        return h.reply(data, text, echo)
    if name == "echo-content-cors.py":
        for key, req in [(acah, "Headers"), (acam, "Method")]:
            if value := h.headers.get("Access-Control-Request-" + req):
                cors[key] = field(value)
        return h.reply(data, text, {**cors, **echo})
    if name == "corsenabled.py":
        if "delay" in opt:
            time.sleep(min(5, max(0, int(opt["delay"]))))
        echo["X-Request-Data"] = field(data.decode("latin1"))
        return h.reply(b"Test", text, {
            acao: "*", acac: "true", acam: "GET, POST, PUT, FOO",
            acah: "x-test, x-foo" + (", content-type" if "safelist_content_type" in opt else ""),
            "Access-Control-Expose-Headers": ", ".join(echo), **echo,
        })
    if name == "access-control-basic-allow-star.py":
        return h.reply(allowed, text, {acao: "*"})
    if name == "access-control-basic-allow.py":
        return h.reply(allowed, text, cors)
    if name == "access-control-basic-allow-no-credentials.py":
        return h.reply(allowed, text, {acao: origin})
    if name == "access-control-origin-header.py":
        return h.reply(allowed + b"\nHTTP_ORIGIN: " + origin.encode(), text, {acao: "*"})
    if name == "access-control-basic-put-allow.py":
        return h.reply(b"" if preflight else allowed + b"\n" + data, text, {**cors, acam: "PUT"})
    if name.startswith("access-control-preflight-request-"):
        star = name.endswith("returns-star.py")
        if preflight:
            return h.reply(b"", text, {acao: "*" if star else origin, acah: "*" if star else "X-Test"})
        return h.reply(b"PASS", text, {acao: "*"}, 200 if "X-Test" in h.headers else 400)
    if name == "dump-authorization-header.py":
        return h.reply(h.headers.get("Authorization", "none").encode(), "text/html",
                       {**cors, acah: "Authorization"})
    if name in {"redirect.py", "redirect-cors.py"}:
        if "followed" in opt:
            return h.reply(b"MAGIC HAPPENED", text)
        location = field(opt.get("location", path + "?followed"))
        if not (location.startswith(("/xhr/", "/fetch/")) or
                any(location.startswith(addr + "/") for addr in local)):
            return h.send_error(400)
        if path.startswith("/fetch/api/"):
            fields = {**cors, acah: field(opt.get("allow_headers", ""))}
        elif name == "redirect-cors.py":
            fields = {acao: origin} if "allow_origin" in opt else {}
            if "allow_header" in opt:
                fields[acah] = field(opt["allow_header"])
        else:
            fields = {}
        if preflight and "redirect_preflight" not in opt:
            return h.reply(b"", text, {**fields, acam: "GET", age: "1"})
        return h.reply(b"TEST", text, {**fields, "Location": location}, int(opt.get("code", 302)))
    if name == "cors-upload-listener-timing.py" or name.startswith("access-control-basic-preflight-cache") or name == "reset-token.py":
        return request_log(h, name, opt, data, cors)
    return h.send_error(404)


def stream(h, name, args, opt):
    plain = name == "trickle.py"
    broken = name == "bad-chunk-encoding.py"
    count = int(opt.get("count", 50))
    delay = float(opt.get("ms", 500 if plain else 100)) / 1000
    if not 0 <= delay <= 1 or not 0 <= count <= 64:
        return h.send_error(400)
    if plain or broken:
        parts = [b"TEST_TRICKLE\n" if plain else b"TEST_CHUNK"] * count
    else:
        parts = [bytes.fromhex(v) for k, v in args if k == "chunk"]
    if len(parts) > 64 or len(parts) * delay > 30:
        return h.send_error(400)
    if plain or broken:
        time.sleep(delay)
    # Transfer-Encoding: chunked is HTTP/1.1 framing.
    h.protocol_version = "HTTP/1.1"
    h.send_response(200)
    h.send_header("Connection", "close")
    h.send_header("Content-Type", field(opt.get("type", "text/plain")))
    if not plain:
        h.send_header("Transfer-Encoding", "chunked")
    elif "specifylength" in opt:
        h.send_header("Content-Length", str(sum(map(len, parts))))
    h.end_headers()
    for part in parts:
        time.sleep(delay)
        h.wfile.write(part if plain else b"%x\r\n%s\r\n" % (len(part), part))
    if not plain:
        h.wfile.write(b"garbage" if broken else b"0\r\n\r\n")
    h.close_connection = True


def request_log(h, name, opt, data, cors):
    key = opt.get("id", opt.get("token", ""))
    if not re.fullmatch(r"[\w-]{1,128}", key) or len(h.server.stash) >= 512:
        return h.send_error(400)
    text = "text/plain"
    if name == "reset-token.py":
        h.server.stash.pop(key, None)
        return h.reply(b"PASS", text, cors)
    history = h.server.stash.setdefault(key, [])
    if "read" in opt:
        return h.reply(json.dumps(h.server.stash.pop(key)).encode(), "application/json",
                       {"Access-Control-Allow-Origin": "*"})
    if len(history) > 32:
        return h.send_error(400)
    history.append(h.command)
    if name == "cors-upload-listener-timing.py":
        headers = {"Access-Control-Allow-Origin": "*", "Access-Control-Allow-Methods": "POST",
                   "Access-Control-Max-Age": "0"} if opt.get("cors") == "allow" else {}
        return h.reply(data, text, headers)
    expires = name.endswith("timeout.py")
    invalidation = name.endswith("invalidation.py")
    if h.command == "OPTIONS":
        cors["Access-Control-Allow-Methods"] = "PUT, XMETHOD" if invalidation and len(history) > 1 else "PUT"
        if expires or invalidation and len(history) > 1:
            cors["Access-Control-Allow-Headers"] = "x-test"
        cors["Access-Control-Max-Age"] = "1" if expires else "10"
        return h.reply(b"", text, cors)
    if history == ["OPTIONS", "PUT"]:
        return h.reply(b"PASS: First PUT request.", text, cors)
    if expires or invalidation:
        if history[:3] == ["OPTIONS", "PUT", "OPTIONS"] and len(history) == 4 and h.command in ("PUT", "XMETHOD"):
            return h.reply(b"PASS: Second OPTIONS request was sent.", text, cors)
    elif history == ["OPTIONS", "PUT", "PUT"]:
        return h.reply(b"PASS: Second PUT request. Preflight worked.", text, cors)
    return h.reply(b"FAIL " + str(history).encode(), text, cors, 400)
