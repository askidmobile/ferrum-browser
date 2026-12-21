//! WebCodecs buffer ownership, asynchronous lifecycle and end-to-end
//! video decoding with the WPT clips also used in ferrum_media.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal, value::ObjectKind};
use ferrum_net::{HttpClient, Url};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn page(url: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><body>"),
        Url::parse(url).unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, js: &str) -> String {
    let val = rt.eval_script(js).unwrap_or_else(|e| panic!("{e} in {js}"));
    rt.val_to_string(&val)
}
fn wait(rt: &mut JsRuntime, js: &str) {
    let until = Instant::now() + Duration::from_secs(10);
    while eval(rt, js) != "true" {
        rt.tick_timers_and_raf();
        assert!(Instant::now() < until, "{js}: {:?}", rt.console);
        std::thread::sleep(Duration::from_millis(2))
    }
}
#[test]
fn secure_window_and_worker_exposure_and_config_queries() {
    let names = "[typeof VideoDecoder,typeof VideoFrame,typeof EncodedVideoChunk].join()";
    let mut http = page("http://video.test/");
    assert_eq!(eval(&mut http, names), "undefined,undefined,undefined");
    let mut rt = page("https://video.test/");
    assert_eq!(eval(&mut rt, names), "function,function,function");
    eval(
        &mut rt,
        r#"
        var workerAnswer="",answers=[], cfg={codec:"vp09.00.10.08", codedWidth:320, codedHeight:240, extra:"unused"};
        VideoDecoder.isConfigSupported(cfg).then(r=>answers[0]=[r.supported,r.config.codec,r.config.codedWidth,"extra" in r.config].join());
        cfg.codec="";
        VideoDecoder.isConfigSupported({codec:"vp09.02.10.10"}).then(r=>answers[1]=r.supported);
        VideoDecoder.isConfigSupported({codec:"vp09.00.10.08",codedWidth:640}).catch(e=>answers[2]=e.name);
        VideoDecoder.isConfigSupported(cfg).catch(e=>answers[3]=e.name);
        const w=new Worker(URL.createObjectURL(new Blob([
            'postMessage([isSecureContext,typeof VideoDecoder,typeof VideoFrame,typeof EncodedVideoChunk].join());close();'
        ],{type:"application/javascript"})));
        w.onmessage=e=>workerAnswer=e.data;
    "#,
    );
    wait(&mut rt, "workerAnswer.length>0 && answers.length===4");
    assert_eq!(
        eval(&mut rt, "workerAnswer"),
        "true,function,function,function"
    );
    let supported = ferrum_media::Decoder::supports(ferrum_media::Codec::Vp9);
    assert_eq!(
        eval(&mut rt, "answers.join('/')"),
        format!("{supported},vp09.00.10.08,320,false/false/TypeError/TypeError")
    );
}
#[test]
fn chunks_copy_only_the_view_and_honor_transfer_and_brand() {
    let mut rt = page("https://video.test/");
    let s = eval(
        &mut rt,
        r#"
        const bytes = new Uint8Array([99,11,22,33,44,99]);
        const c=new EncodedVideoChunk({type:"key",timestamp:-320,duration:27,data:bytes.subarray(1,5),transfer:[bytes.buffer]});
        const result=new Uint8Array(6);c.copyTo(new DataView(result.buffer,1,4));
        function err(f){try{f();return "no"}catch(e){return e.name}}
        [bytes.length,c instanceof EncodedVideoChunk,c.byteLength,c.timestamp,c.duration,c.type,result.join(),
         err(()=>c.copyTo(new Uint8Array(3))),
         err(()=>c.copyTo({})),
         err(()=>EncodedVideoChunk({})),
         err(()=>new EncodedVideoChunk({timestamp:42,type:"other",data:result})),
         err(()=>new EncodedVideoChunk({timestamp:42,type:"key",data:result,transfer:[result.buffer,result.buffer]})),
         result.length].join("/")
    "#,
    );
    assert_eq!(
        s,
        "0/true/4/-320/27/key/0,11,22,33,44,0/TypeError/TypeError/TypeError/TypeError/DataCloneError/6"
    );
}
#[test]
fn nv12_plane_layouts_copy_shared_clones_and_close_independently() {
    let mut rt = page("https://video.test/");
    eval(
        &mut rt,
        r#"
        const input=new Uint8Array([20,21,0,30,31,0,100,200]);
        const f=new VideoFrame(input,{format:"NV12",codedWidth:2,codedHeight:2,timestamp:7,
           layout:[{offset:0,stride:3},{offset:6,stride:2}]});
        input[0]=0;
        const clone=f.clone();f.close();f.close();
        const dst=new Uint8Array(8);var result="",err="",sizeErr="";
        const opts={layout:[{offset:2,stride:2},{offset:0,stride:2}]};
        clone.copyTo(dst.subarray(1,7),opts).then(l=>result=l.map(p=>[p.offset,p.stride].join()).join("/"));
        f.copyTo(dst).catch(e=>err=e.name);
        clone.copyTo(new Uint8Array(5)).catch(e=>sizeErr=e.name);
    "#,
    );
    rt.collect_garbage();
    wait(&mut rt, "!!result && !!err && !!sizeErr");
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [f.format===null,f.codedWidth,clone.format,clone.timestamp,clone.duration===null,clone.codedWidth,
         clone.visibleRect.height,clone.allocationSize(),clone.allocationSize(opts),result,dst.join(),err,sizeErr].join("/")
    "#
        ),
        "true/0/NV12/7/true/2/2/6/6/2,2/0,2/0,100,200,20,21,30,31,0/InvalidStateError/TypeError"
    );
}

#[test]
fn decoder_control_queue_aborts_pending_flush_and_reports_unsupported_codec() {
    let mut rt = page("https://video.test/");
    let s = eval(
        &mut rt,
        r#"
        var log=[], error=null, result="", failed;
        function err(f){try{f();return "no"}catch(e){return e.name}}
        var d=new VideoDecoder({output:f=>log.push("output"),error:e=>error=e});
        const bad={codec:"unknown"};
        const delta=new EncodedVideoChunk({type:"delta",data:new Uint8Array([0]),timestamp:1});
        const key=new EncodedVideoChunk({type:"key",data:new Uint8Array([1]),timestamp:2});
        log.push(d.state,d instanceof EventTarget,err(()=>d.decode(delta)));
        d.configure({codec:"vp09.00.10.08"});
        log.push(d.state,err(()=>d.decode(delta)),err(()=>d.decode(key)));
        d.flush().catch(e=>result=e.name);
        d.reset();
        log.push(d.state,d.decodeQueueSize);
        d.configure(bad);
        d.flush().catch(e=>failed=e);
        log.join()
    "#,
    );
    assert_eq!(
        s,
        "unconfigured,true,InvalidStateError,configured,DataError,DataError,unconfigured,0"
    );
    rt.collect_garbage();
    wait(&mut rt, "!!error && !!result && !!failed");
    assert_eq!(
        eval(
            &mut rt,
            r#"[result,error.name,error===failed,d.state,d.decodeQueueSize,err(()=>d.close())].join()"#
        ),
        "AbortError,NotSupportedError,true,closed,0,InvalidStateError"
    );
}
#[test]
#[ignore = "Requires WPT movie_5.webm and system VP9 decoder"]
fn vp9_decode_outputs_real_frames_then_flushes_and_restarts() {
    let path = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap())
        .join("movie_5.webm");
    let mut bytes: Arc<[u8]> = std::fs::read(path).unwrap().into();
    let movie = ferrum_media::Movie::open(&mut bytes).unwrap();
    let track = movie.tracks.iter().find(|t| t.is_video()).unwrap();
    let mut rt = page("https://video.test/");
    eval(
        &mut rt,
        r#"
        var frames=[], errors=[], dequeues=0, copies=[], flushed=false, first, firstQueue;
        var d=new VideoDecoder({
          error:e=>errors.push(e.name),
          output:f=>{
            if(!first) firstQueue=d.decodeQueueSize;
            frames.push([f.timestamp,f.duration,f.format,f.codedWidth,f.codedHeight].join());
            if(!first || frames.length===80){
                if (!first) first=f.clone();
                const dst=new Uint8Array(f.allocationSize());
                f.copyTo(dst).then(l=>{
                    if (l.length===2 && l[0].stride===320 && l[1].offset===76800)
                        copies.push(dst);
                });
            }
            f.close();
          }
        });
        d.addEventListener("dequeue",()=>dequeues++);
        d.configure({codec:"vp09.00.10.08",codedWidth:320,codedHeight:240});
    "#,
    );
    let mut expected = Vec::new();
    for (n, frame) in track.frames.iter().enumerate() {
        let packet = track.packet(frame, &mut bytes).unwrap();
        let id = rt.alloc_obj(None, ObjectKind::ArrayBuffer(packet.into()));
        rt.set_global("packet", JsVal::Object(id));
        let kind = if frame.key { "key" } else { "delta" };
        eval(
            &mut rt,
            &format!(
                r#"var c=new EncodedVideoChunk({{type:"{kind}",timestamp:{},duration:{},data:packet}});d.decode(c)"#,
                frame.pts, frame.duration
            ),
        );
        if n == 0 {
            eval(&mut rt, "var initial=c");
        }
        expected.push(format!("{},{},NV12,320,240", frame.pts, frame.duration));
    }
    assert_eq!(eval(&mut rt, "d.decodeQueueSize"), "120");
    eval(
        &mut rt,
        "d.flush().then(()=>flushed=true,e=>errors.push(e.name))",
    );
    rt.collect_garbage();
    wait(&mut rt, "flushed || errors.length>0");
    assert_eq!(eval(&mut rt, "errors.join()"), "");
    assert_eq!(eval(&mut rt, "frames.join('/')"), expected.join("/"));
    assert_eq!(
        eval(
            &mut rt,
            "[copies.length,dequeues>0,d.decodeQueueSize,first.allocationSize(), firstQueue < 120].join()"
        ),
        "2,true,0,115200,true"
    );
    // This test clip can contain identical solid frames. Compare actual
    // output against a separate direct decode, omitting NV12 row padding.
    let ferrum_media::Encoding::Encoded(cfg) = track.format() else {
        panic!()
    };
    let mut reference = ferrum_media::Decoder::open(cfg).unwrap();
    let mut count = 0;
    for frame in track.frames.iter().map(Some).chain([None]) {
        if let Some(f) = frame {
            let packet = track.packet(f, &mut bytes).unwrap();
            reference
                .submit(&packet, f.pts, f.duration as i64, f.key)
                .unwrap();
        } else {
            reference.finish().unwrap();
        }
        while let Some(sample) = reference.receive().unwrap() {
            count += 1;
            if !matches!(count, 1 | 80) {
                continue;
            }
            let ferrum_media::Format::Nv12 { pitch, rows, .. } = sample.format else {
                panic!()
            };
            let v = rt
                .eval_script(if count == 1 { "copies[0]" } else { "copies[1]" })
                .unwrap();
            let copied = rt.extract_buffer_source(&v).unwrap();
            assert_eq!(copied.len(), 115200);
            assert!(copied[76800..].iter().any(|&b| b != 0));
            for (row, dst) in copied.chunks_exact(320).enumerate() {
                let source_row = if row < 240 {
                    row
                } else {
                    rows as usize + row - 240
                };
                let begin = source_row * pitch as usize;
                assert_eq!(
                    dst,
                    &sample.data[begin..begin + 320],
                    "frame {count} row {row}"
                );
            }
        }
    }
    assert_eq!(count, 120);
    eval(
        &mut rt,
        "flushed=false; d.decode(initial); d.flush().then(()=>flushed=true,e=>errors.push(e.name))",
    );
    wait(&mut rt, "flushed || errors.length>0");
    // A reset from an event callback cancels the previous pipe even when the
    // native worker has already placed frames into the reply channel.
    eval(
        &mut rt,
        r#"
        var aborted="", left=-1;
        d.ondequeue=()=>{ if(left<0){left=d.decodeQueueSize;d.reset();} };
        d.decode(initial);
        d.decode(initial);
        d.flush().catch(e=>aborted=e.name);
    "#,
    );
    wait(&mut rt, "aborted!==''");
    assert_eq!(
        eval(&mut rt, "[aborted,left,d.state,d.decodeQueueSize].join()"),
        "AbortError,1,unconfigured,0"
    );
    assert_eq!(
        eval(
            &mut rt,
            "d.close();[d.state,frames.length,errors.length].join()"
        ),
        "closed,121,0"
    );
}

#[test]
fn config_only_advertises_supported_profiles_and_packet_formats() {
    let mut rt = page("https://video.test/");
    eval(
        &mut rt,
        r#"
        var result="";
        const base={codedWidth:320,codedHeight:240};
        Promise.all([
           {codec:'avc1.640028', ...base, description:new Uint8Array([1,100,0,40])},
           {codec:'av01.0.05M.10', ...base},
           {codec:'avc1.640028'},
           {codec:'avc1.640028', ...base, hardwareAcceleration:'no-preference'},
           {codec:'av01.0.05M.08', ...base},
           {codec:'vp09.00.10.08', codedWidth:20000,codedHeight:10000}
        ].map(c=>VideoDecoder.isConfigSupported(c).then(r=>r.supported))).then(a=>result=a.join());
    "#,
    );
    wait(&mut rt, "result!==''");
    let avc = ferrum_media::Decoder::supports(ferrum_media::Codec::H264);
    let av1 = ferrum_media::Decoder::supports(ferrum_media::Codec::Av1);
    assert_eq!(
        eval(&mut rt, "result"),
        format!("false,false,false,{avc},{av1},false")
    );
}

#[test]
fn vp8_and_hevc_configs_require_supported_profiles_and_in_band_headers() {
    let mut rt = page("https://video.test/");
    eval(
        &mut rt,
        r#"
        var result="", errors=[];
        const base={codedWidth:640,codedHeight:360,hardwareAcceleration:"no-preference"};
        Promise.all([
           {codec:"vp8", ...base},
           {codec:"hvc1.1.6.L93.B0", ...base},
           {codec:"hev1.1.6.L93.B0", ...base},
           {codec:"hvc1.2.4.L93.B0", ...base},
           {codec:"hev1.1.6.L93.B0", ...base,description:new Uint8Array([1,1,0])},
           {codec:"vp8", ...base,description:new Uint8Array([1])},
           {codec:"vp8.1", ...base},
           {codec:"hev1.1.6.H93.B0", ...base}
        ].map(c=>VideoDecoder.isConfigSupported(c).then(r=>r.supported))).then(a=>result=a.join());
        var d=new VideoDecoder({output:f=>f.close(),error:e=>errors.push(e.name)});
        for (const [codec,bytes] of [
            ["vp8",[48,0,0,0,0,0,64,1,240,0,0]],
            ["vp8",[48,0,0,157,1,42,64,1,240,0]],
            ["hvc1.1.6.L93.B0",[0,0,0,3,40,1,175]],
            ["hev1.1.6.L93.B0",[0,0,1,40,1,175]]
        ]) {
            d.configure({codec,...base});
            try {
                d.decode(new EncodedVideoChunk({type:"key",timestamp:0,data:new Uint8Array(bytes)}));
                errors.push("accepted");
            } catch(e) { errors.push(e.name); }
        }
        d.reset();
        d.close();
    "#,
    );
    wait(&mut rt, "result!==''");
    let vp8 = ferrum_media::Decoder::supports(ferrum_media::Codec::Vp8);
    let hevc = ferrum_media::Decoder::supports(ferrum_media::Codec::Hevc);
    assert_eq!(
        eval(&mut rt, "result"),
        format!("{vp8},{hevc},{hevc},false,false,false,false,false")
    );
    assert_eq!(
        eval(&mut rt, "errors.join()"),
        "DataError,DataError,DataError,DataError"
    );
}

#[test]
#[ignore = "Requires WPT webcodecs h264.mp4, h265.mp4, vp8.webm, vp9.mp4, av1.mp4 and system video decoders"]
fn wpt_codec_switching_preserves_real_frames_and_output_timing() {
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let mut rt = page("https://video.test/");
    eval(
        &mut rt,
        r#"
        var error="", out=[], seen=[], done=false;
        var d=new VideoDecoder({error:e=>error=e.name,output:f=>{
            out.push([f.timestamp,f.duration,f.codedWidth,f.codedHeight].join('/'));
            let data=new Uint8Array(f.allocationSize());
            f.copyTo(data).then(()=>seen.push(data));
            f.close();
        }});
    "#,
    );
    for (file, codec) in [
        ("h264.mp4", "avc1.64000B"),
        ("vp8.webm", "vp8"),
        ("h265.mp4", "hvc1.1.6.L93.B0"),
        ("h265.mp4", "hev1.1.6.L93.B0"),
        ("vp9.mp4", "vp09.00.10.08"),
        ("av1.mp4", "av01.0.05M.08"),
    ] {
        let mut bytes: Arc<[u8]> = std::fs::read(base.join(file)).unwrap().into();
        let movie = ferrum_media::Movie::open(&mut bytes).unwrap();
        let track = movie.tracks.iter().find(|t| t.is_video()).unwrap();
        let (w, h) = track.dimensions().unwrap();
        // For VP8 and HEVC the sequence defines the actual coded size.
        // The configuration can provide a size hint from a different source.
        let (cw, ch) = if matches!(file, "vp8.webm" | "h265.mp4") {
            (640, 360)
        } else {
            (w, h)
        };
        eval(
            &mut rt,
            &format!(
                "out=[];seen=[];done=false;var config={{codec:'{codec}',codedWidth:{cw},codedHeight:{ch},hardwareAcceleration:'no-preference'}};d.configure(config)"
            ),
        );
        if matches!(file, "vp8.webm" | "h265.mp4") {
            let packet = track.packet(&track.frames[0], &mut bytes).unwrap();
            let id = rt.alloc_obj(None, ObjectKind::ArrayBuffer(packet.into()));
            rt.set_global("firstPacket", JsVal::Object(id));
            eval(
                &mut rt,
                r#"
                var resetResult="";
                d.decode(new EncodedVideoChunk({type:"key",timestamp:-1,data:firstPacket}));
                d.flush().then(()=>resetResult="flushed",e=>resetResult=e.name);
                d.reset();
            "#,
            );
            wait(&mut rt, "resetResult!==''");
            assert_eq!(
                eval(
                    &mut rt,
                    "[resetResult,d.state,d.decodeQueueSize,out.length].join()"
                ),
                "AbortError,unconfigured,0,0"
            );
            eval(&mut rt, "d.configure(config)");
        }
        let mut timestamps = vec![];
        for frame in &track.frames {
            let packet = track.packet(frame, &mut bytes).unwrap();
            let id = rt.alloc_obj(None, ObjectKind::ArrayBuffer(packet.into()));
            rt.set_global("src", JsVal::Object(id));
            let kind = if frame.key { "key" } else { "delta" };
            eval(
                &mut rt,
                &format!(
                    "d.decode(new EncodedVideoChunk({{type:'{kind}',timestamp:{},duration:{},data:src}}))",
                    frame.pts, frame.duration
                ),
            );
            timestamps.push((frame.pts, frame.duration));
        }
        eval(&mut rt, "d.flush().then(()=>done=true,e=>error=e.name)");
        wait(&mut rt, "done || error!==''");
        assert_eq!(eval(&mut rt, "error"), "", "{file}");
        timestamps.sort();
        assert_eq!(
            eval(&mut rt, "out.join()"),
            timestamps
                .iter()
                .map(|(pts, duration)| format!("{pts}/{duration}/{w}/{h}"))
                .collect::<Vec<_>>()
                .join(","),
            "{file}"
        );
        assert_eq!(
            eval(&mut rt, "[seen.length,d.decodeQueueSize].join()"),
            "10,0",
            "{file}"
        );
        let mut pictures = Vec::new();
        for i in 0..10 {
            let v = rt.eval_script(&format!("seen[{i}]")).unwrap();
            let pixels = rt.extract_buffer_source(&v).unwrap();
            assert_eq!(pixels.len(), (w * h * 3 / 2) as usize);
            assert!(pixels.iter().any(|&v| v != 0), "{file}");
            pictures.push(pixels);
        }
        assert!(
            pictures.windows(2).any(|w| w[0] != w[1]),
            "{file} must show changing content"
        );
    }
    eval(&mut rt, "d.close()");
}
