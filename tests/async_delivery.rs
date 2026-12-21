//! Deliberately separates time on the document thread from elapsed network time.
//! Uses only public API so the same benchmark can run on an older revision.
use ferrum_css::MediaViewport;
use ferrum_js::{JsRuntime, JsVal};
use ferrum_net::{HttpClient, Url};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

fn runtime(base: &str, html: &str) -> JsRuntime {
    JsRuntime::new(
        ferrum_html::parse_html(html),
        Url::parse(base).unwrap(),
        HttpClient::new(),
    )
}

fn number(rt: &mut JsRuntime, key: &str) -> usize {
    let value = rt.get_prop(&JsVal::Object(rt.global_obj), key).unwrap();
    let JsVal::Number(n) = value else {
        panic!("{}: {:?}", key, value)
    };
    n as usize
}

fn wait_for_body(rt: &JsRuntime, size: usize) {
    let begin = Instant::now();
    while !rt
        .collect_active_transfers()
        .iter()
        .any(|transfer| transfer.size_bytes >= size)
    {
        assert!(
            begin.elapsed() < Duration::from_secs(10),
            "transport did not finish"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn streaming(body: Vec<u8>, script: &str) -> JsRuntime {
    let size = body.len();
    let site = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut rt = runtime(&format!("http://{}/", site.local_addr().unwrap()), "<body>");
    let server = std::thread::spawn(move || {
        let (mut client, _) = site.accept().unwrap();
        let mut head = Vec::new();
        let mut buf = [0; 1024];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = client.read(&mut buf).unwrap();
            assert!(n > 0);
            head.extend_from_slice(&buf[..n]);
        }
        write!(client, "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n").unwrap();
        client.write_all(&body).unwrap();
    });
    rt.eval_script(script).unwrap();
    // Let the network thread get ahead of the document, as it does during
    // a previous busy frame. Do not count socket setup towards frame costs.
    wait_for_body(&rt, size);
    server.join().unwrap();
    rt
}

fn images(n: usize) -> JsRuntime {
    let mut rt = runtime("https://example.test/", &"<img src='/image.png'>".repeat(n));
    rt.eval_script("var seen=0;for (const el of document.querySelectorAll('img')) el.onload=()=>{seen++;const t=performance.now();while(performance.now()-t<0.25){}}").unwrap();
    let vp = MediaViewport {
        width: 640.,
        height: 480.,
        dark_mode: false,
        reduced_motion: false,
    };
    for id in rt.doc.get_elements_by_tag_name(rt.doc.root(), "img") {
        assert!(rt.select_image(id, vp, 1.).is_some());
        rt.finish_image(id, true);
    }
    rt
}

fn measure(rt: &mut JsRuntime, first: u128, count: usize, image: bool) -> [u128; 3] {
    let start = Instant::now();
    let mut ticks = 0;
    let mut worst = first;
    while number(rt, "seen") < count {
        let now = Instant::now();
        if image {
            rt.flush_image_events();
        }
        rt.tick_scroll_frame();
        worst = worst.max(now.elapsed().as_micros());
        ticks += 1;
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            rt.console
        );
        std::thread::yield_now();
    }
    assert_eq!(number(rt, "seen"), count);
    [worst, start.elapsed().as_micros() + first, ticks]
}

#[test]
#[ignore = "local latency benchmark, run with --ignored --nocapture"]
fn async_delivery_latency() {
    const SIZE: usize = 4 * 1024 * 1024;
    const ROWS: usize = 20000;
    let mut results = [Vec::new(), Vec::new(), Vec::new()];
    for _ in 0..5 {
        let mut rt = streaming(
            vec![42; SIZE],
            r#"
          var seen=0;
          fetch('/burst').then(async response=>{
            const reader=response.body.getReader();
            let n=0;
            for(;;){
              const chunk=await reader.read();
              if(chunk.done){seen=n;break;}
              const t=performance.now();while(performance.now()-t<0.25){}
              n+=chunk.value.byteLength;
            }
          });
        "#,
        );
        results[0].push(measure(&mut rt, 0, SIZE, false));
        let mut rt = runtime("https://example.test/", "<body>");
        let data = format!(
            "[{}null]",
            r#"{"title":"Страница","id":1234,"url":"https://example.test/v","enabled":true},"#
                .repeat(ROWS)
        );
        rt.set_global("data", JsVal::str(data));
        rt.eval_script("var seen=0;var response=new Response(data);")
            .unwrap();
        let now = Instant::now();
        rt.eval_script("response.json().then(rows=>{seen=rows.length});")
            .unwrap();
        let first = now.elapsed().as_micros();
        results[1].push(measure(&mut rt, first, ROWS + 1, false));
        let mut rt = images(128);
        results[2].push(measure(&mut rt, 0, 128, true));
    }
    for (name, mut samples) in ["fetch", "json", "images"].into_iter().zip(results) {
        samples.sort_unstable();
        println!(
            "{name}: median worst turn {} us, samples [max turn us, total us, polls] {samples:?}",
            samples[2][0]
        );
    }
}

fn settled(rt: &mut JsRuntime) {
    let start = Instant::now();
    loop {
        rt.tick_timers_and_raf();
        if number(rt, "seen") > 0 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            rt.console
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn eval(rt: &mut JsRuntime, script: &str) -> String {
    let value = rt.eval_script(script).unwrap();
    rt.val_to_string(&value)
}

#[test]
fn same_request_yields_before_terminal_without_losing_data() {
    const N: usize = 2 * 1024 * 1024 + 3;
    let mut rt = streaming(
        (0..N).map(|n| n as u8).collect(),
        r#"
        var seen=0, total=0, bad=false, ends=0;
        fetch('/many').then(async r=>{
            const reader = r.body.getReader();
            for (;;) {
                const {value,done} = await reader.read();
                if (done){ends++;seen=1;break}
                bad ||= value[0] !== (total & 255);
                total += value.length;
                bad ||= value[value.length-1] !== ((total-1) & 255);
            }
        })
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(number(&mut rt, "seen"), 0);
    assert!(number(&mut rt, "total") <= 512 * 1024);
    assert!(rt.has_pending_requests());
    rt.collect_garbage();
    settled(&mut rt);
    assert_eq!(
        eval(&mut rt, "[total,bad,ends].join()"),
        format!("{N},false,1")
    );
    assert_eq!(rt.transfers.last().unwrap().size_bytes, N);
}

#[test]
fn xhr_terminal_waits_for_the_last_fragment_and_reopen_drops_the_tail() {
    const N: usize = 1024 * 1024 + 73;
    let mut rt = streaming(
        vec![1; N],
        r#"
        var x=new XMLHttpRequest(), seen=0, n=0, log=[];
        x.open('GET','/large'); x.responseType='arraybuffer';
        x.onload=()=>{n=x.response.byteLength;log.push('load')};
        x.onloadend=()=>{log.push('end');seen++};
        x.send()
    "#,
    );
    rt.tick_timers_and_raf();
    assert_eq!(number(&mut rt, "seen"), 0);
    settled(&mut rt);
    assert_eq!(
        eval(&mut rt, "[n,log,seen].join()"),
        format!("{N},load,end,1")
    );

    let mut rt = streaming(
        vec![1; N],
        r#"
        var x=new XMLHttpRequest(), seen=0, progress=0;
        x.open('GET','/large');
        x.onload=()=>seen++;
        x.onprogress=()=>{progress++;Promise.resolve().then(()=>x.open('GET','/unsent'))};
        x.send();
    "#,
    );
    for _ in 0..8 {
        rt.tick_timers_and_raf();
    }
    assert_eq!(
        eval(&mut rt, "[progress,seen,x.readyState].join()"),
        "1,0,1"
    );
}

#[test]
fn abort_from_microtask_discards_buffered_data_and_terminal_event() {
    let mut rt = streaming(
        vec![2; 1024 * 1024],
        r#"
        var controller=new AbortController(), reads=0, seen=0, reason={};
        fetch('/many',{signal:controller.signal}).then(async r=>{
            const reader=r.body.getReader();
            await reader.read();
            reads++;
            Promise.resolve().then(()=>controller.abort(reason));
            try { await Promise.resolve(); await reader.read(); reads++; }
            catch(e){ seen = e===reason ? 1 : 2; }
        })
    "#,
    );
    settled(&mut rt);
    assert_eq!(eval(&mut rt, "[reads,seen].join()"), "1,1");
}

#[test]
fn large_json_preserves_the_grammar_and_its_partial_objects_across_gc() {
    let mut rt = runtime("https://example.test/", "<body>");
    let data = format!(
        "{}[{}null]",
        "\u{feff}",
        r#"{"dup":1,"dup":2,"n":-0,"__proto__":"ok","s":"\ud800","k":[1,2]},"#.repeat(6000)
    );
    rt.set_global("data", JsVal::str(data));
    rt.eval_script(
        r#"
        var seen=0, response=new Response(data), output;
        response.json().then(v=>{output=v;seen=1},e=>{output=e;seen=2});
    "#,
    )
    .unwrap();
    assert_eq!(number(&mut rt, "seen"), 0);
    assert_eq!(eval(&mut rt, "response.bodyUsed"), "true");
    let begin = Instant::now();
    let mut ticks = 0;
    while number(&mut rt, "seen") == 0 {
        rt.tick_scroll_frame();
        if ticks < 4 {
            rt.collect_garbage();
        }
        ticks += 1;
        assert!(begin.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(ticks > 1);
    assert_eq!(
        eval(
            &mut rt,
            r#"
        var first=output[0],last=output[5999];
        [seen,output.length,first.dup,Object.is(first.n,-0),first.__proto__,
         Object.getPrototypeOf(last)===Object.prototype,last.s.charCodeAt(0),last.k[1]].join()
    "#
        ),
        "1,6001,2,true,ok,true,55296,2"
    );
}

#[test]
fn streamed_json_decodes_split_characters_and_rejects_trailing_data() {
    for invalid in [false, true] {
        let mut bytes = b"\xef\xbb\xbf".to_vec();
        bytes.extend_from_slice(b"{\"s\":\"");
        bytes.resize(65535, b'a');
        bytes.extend_from_slice("😀".as_bytes());
        bytes.extend_from_slice(b"\xff\"}");
        if invalid {
            bytes.push(b'x');
        }
        let mut rt = streaming(
            bytes,
            r#"
            var seen=0, log='';
            fetch('/json').then(r=>r.json()).then(
                v=>{log=v.s.slice(-3);seen=1},
                e=>{log=e.name;seen=1}
            );
        "#,
        );
        settled(&mut rt);
        assert_eq!(
            eval(&mut rt, "log"),
            if invalid { "SyntaxError" } else { "😀�" }
        );
    }
}

#[test]
fn stop_rejects_an_unpublished_body_once() {
    let mut rt = runtime("https://example.test/", "<body>");
    rt.set_global("data", JsVal::str(format!("[{}0]", "1,".repeat(100000))));
    rt.eval_script(
        r#"
        var seen=0, log=[];
        new Response(data).json().then(()=>log.push('ok'),e=>log.push(e.name)).then(()=>seen++);
    "#,
    )
    .unwrap();
    rt.tick_scroll_frame();
    rt.cancel_all_requests_for_stop();
    rt.cancel_all_requests_for_stop();
    rt.collect_garbage();
    settled(&mut rt);
    assert_eq!(eval(&mut rt, "[seen,log].join()"), "1,AbortError");
    assert!(!rt.has_pending_requests());
}

#[test]
fn image_events_keep_the_tail_live_and_cancel_a_replaced_source() {
    let mut rt = images(90);
    rt.flush_image_events();
    assert!((1..=32).contains(&number(&mut rt, "seen")));
    assert!(rt.has_fast_active_work(Duration::ZERO));
    rt.eval_script("document.querySelectorAll('img')[89].src='/replacement.png'")
        .unwrap();
    for _ in 0..100 {
        rt.flush_image_events();
    }
    assert_eq!(number(&mut rt, "seen"), 89);
}
