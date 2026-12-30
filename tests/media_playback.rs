//! DOM-to-player integration. The mandatory tests use only generated PCM
//! silence. The optional WPT fixture additionally exercises real codecs.
#[allow(dead_code)]
mod common;
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url, base64};
use std::time::{Duration, Instant};

fn runtime(html: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(html),
        Url::parse("https://player.example/").unwrap(),
        HttpClient::new(),
    )
}
fn run(rt: &mut JsRuntime, s: &str) -> String {
    let value = rt
        .eval_script(s)
        .unwrap_or_else(|e| panic!("script error {}", e));
    rt.val_to_string(&value)
}
fn wait(rt: &mut JsRuntime, s: &str) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        rt.tick_timers_and_raf();
        if run(rt, s) == "true" {
            break;
        }
        assert!(
            Instant::now() < end,
            "timeout on {s} console {:?}",
            rt.console
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn wav() -> Vec<u8> {
    let mut data=b"RIFF\x24\x7d\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\0\x7d\0\0".to_vec();
    data.resize(32044, 0);
    data
}

#[test]
fn time_ranges_are_distinct_read_only_snapshots_with_shared_methods() {
    let mut rt = runtime("<video id=p muted></video>");
    assert_eq!(run(&mut rt, r#"
        var a=p.buffered,b=p.buffered,errors=[];
        try{a.length=4}catch(e){}
        for(let f of [()=>a.start(),()=>a.start.call({},0),()=>a.end(0)]) {
            try{f()}catch(e){errors.push(e.name)}
        }
        [a instanceof TimeRanges,a!==b,a.start===b.start,a.end===b.end,a.length,errors.join()].join()
    "#), "true,true,true,true,0,TypeError,TypeError,IndexSizeError");
    rt.collect_garbage();
    assert_eq!(run(&mut rt, "a.length===0 && Object.getPrototypeOf(b)===TimeRanges.prototype"), "true");
}

#[test]
fn played_preserves_disjoint_intervals_without_inventing_playback_across_a_seek() {
    let mut rt = runtime("<audio id=p muted></audio>");
    run(&mut rt, &format!("p.src='data:audio/wav;base64,{}'; p.play()", base64::encode(&wav())));
    wait(&mut rt, "p.currentTime>0.04 && p.played.length===1");
    run(&mut rt, "p.pause(); var initial=p.played; p.currentTime=1.5");
    wait(&mut rt, "!p.seeking && p.currentTime===1.5");
    assert_eq!(run(&mut rt,
        "p.played.end(0)===initial.end(0) && initial.end(0)<1"), "true");
    run(&mut rt, "p.play()");
    wait(&mut rt, "p.currentTime>1.57");
    assert_eq!(run(&mut rt, r#"
        p.pause();
        [p.played.length,p.played.start(1)>=1.5,p.played.end(1)>1.55,initial.length].join()
    "#), "2,true,true,1");
}

#[test]
fn playing_precedes_play_fulfillment_even_when_its_listener_pauses() {
    let mut rt = runtime("<audio id=p muted></audio>");
    run(&mut rt, &format!(r#"
        var order=[], p=document.getElementById('p');
        p.src='data:audio/wav;base64,{}';
        p.oncanplay=()=>order.push('canplay');
        p.oncanplaythrough=()=>order.push('through');
        p.onplaying=()=>{{ order.push('playing'); p.pause(); }};
        p.onpause=()=>order.push('pause');
        p.play().then(()=>order.push('resolved'),e=>order.push(e.name));
    "#, base64::encode(&wav())));
    wait(&mut rt, "order.includes('pause') && order.includes('through')");
    assert_eq!(run(&mut rt, "order.join()"), "canplay,playing,resolved,through,pause");
}

#[test]
fn paused_before_playback_rejects_after_pause_and_keeps_later_play_separate() {
    let mut rt = runtime("<audio id=p muted></audio>");
    run(&mut rt, &format!(r#"
        var order=[], p=document.getElementById('p');
        p.src='data:audio/wav;base64,{}';
        p.onplay=()=>order.push('play');
        p.onpause=()=>order.push('pause');
        p.onplaying=()=>order.push('playing');
        p.play().then(()=>order.push('early'),e=>order.push(e.name));
        p.pause();
        p.play().then(()=>order.push('second'));
        order.push('sync');
    "#, base64::encode(&wav())));
    rt.collect_garbage();
    wait(&mut rt, "order.includes('second') && order.includes('playing')");
    assert_eq!(run(&mut rt, "order.join()"), "sync,play,pause,AbortError,play,playing,second");
}
#[test]
fn muted_play_promises_timeline_seek_and_end() {
    let mut rt = runtime("<!doctype html><body><audio id='p' controls muted></audio>");
    run(
        &mut rt,
        &format!(
            r#"
        var p=document.getElementById('p'), seen=[], done=0;
        for(let event of ['loadstart','loadedmetadata','loadeddata','play','playing','pause','seeking','seeked','ended'])p.addEventListener(event,()=>seen.push(event));
        p.src="data:audio/wav;base64,{}"; p.play().then(()=>done=1,()=>done=-1);
    "#,
            base64::encode(&wav())
        ),
    );
    wait(&mut rt, "done===1 && p.currentTime>0.04");
    assert_eq!(
        run(
            &mut rt,
            "[p.duration,p.buffered.length,p.buffered.end(0),p.paused,p.readyState,p.networkState,p.muted,p.controls].join('|')"
        ),
        "2|1|2|false|4|1|true|true"
    );
    assert_eq!(
        run(&mut rt, "p.pause();p.currentTime=1.8;p.paused && p.seeking"),
        "true"
    );
    wait(&mut rt, "!p.seeking && p.currentTime===1.8");
    run(&mut rt, "p.play()");
    wait(&mut rt, "p.ended && p.paused");
    let events = run(&mut rt, "seen.join(',')");
    for name in [
        "loadstart",
        "loadedmetadata",
        "loadeddata",
        "playing",
        "pause",
        "seeking",
        "seeked",
        "ended",
    ] {
        assert!(events.split(',').any(|e| e == name), "{events}");
    }
}
#[test]
fn audible_autoplay_requires_real_input_and_load_interrupts_play() {
    let mut rt = runtime("<!doctype html><body><button id='fake'>test</button>");
    run(
        &mut rt,
        r#"
        var p=new Audio(), blocked='', aborted='';
        fake.onclick=()=>p.play().catch(e=>blocked=e.name);
        fake.click();
    "#,
    );
    wait(&mut rt, "blocked==='NotAllowedError'");
    assert_eq!(
        run(
            &mut rt,
            "[p instanceof Audio,p instanceof HTMLAudioElement,p instanceof HTMLMediaElement,p.paused,isNaN(p.duration),p.canPlayType('audio/no-such-codec')].join('|')"
        ),
        "true|true|true|true|true|"
    );
    rt.note_user_input();
    run(&mut rt, "p.play().catch(e=>aborted=e.name);p.load()");
    wait(&mut rt, "aborted==='AbortError'");
}
#[test]
fn blob_url_revocation_and_invalid_ranges() {
    let mut rt = runtime("<!doctype html><body>");
    run(
        &mut rt,
        r#"
        var p=new Audio(), state='', bounds='', blob=new Blob(['not audio']);
        var u=URL.createObjectURL(blob);URL.revokeObjectURL(u);p.src=u;p.muted=true;
        try{p.buffered.end(0)}catch(e){bounds=e.name}
        p.play().catch(e=>state=e.name);
    "#,
    );
    wait(&mut rt, "state==='NotSupportedError'");
    assert_eq!(
        run(
            &mut rt,
            "[bounds,p.error.code,p.networkState,p.paused].join('|')"
        ),
        "IndexSizeError|4|3|true"
    );
}
#[test]
#[ignore = "WPT media/movie_5.mp4 and Windows platform video decoder"]
fn video_metadata_and_frame_callback() {
    let path =
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join("movie_5.mp4");
    let body = base64::encode(&std::fs::read(path).unwrap());
    let mut rt = runtime(&format!(
        r#"<video id="p" muted autoplay><source src="data:video/mp4;base64,{body}" type="video/mp4"></video>"#
    ));
    run(
        &mut rt,
        "var meta=null;p.requestVideoFrameCallback((now,m)=>meta=m)",
    );
    wait(&mut rt, "meta!==null && p.currentTime>0.02");
    assert_eq!(
        run(
            &mut rt,
            "[p.videoWidth,p.videoHeight,meta.width,meta.height,p.paused,p.getVideoPlaybackQuality().totalVideoFrames>0].join('|')"
        ),
        "320|240|320|240|false|true"
    );
}

#[test]
#[ignore = "WPT media/movie_5.mp4 and Windows platform video decoder"]
fn video_quality_counts_only_confirmed_gaps_for_the_active_player() {
    let path =
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join("movie_5.mp4");
    let body = base64::encode(&std::fs::read(path).unwrap());
    let mut rt = runtime(&format!(
        r#"<video id="p" muted autoplay src="data:video/mp4;base64,{body}"></video>"#
    ));
    rt.set_gpu_video_overlay(true);
    let deadline = Instant::now() + Duration::from_secs(5);
    let serial = loop {
        rt.tick_media_only();
        if let Some((_, f)) = rt.active_video_nv12_nodes().first()
            && f.serial & ((1 << 40) - 1) >= 7
        {
            break f.serial;
        }
        assert!(Instant::now() < deadline, "no NV12 pictures");
        std::thread::sleep(Duration::from_millis(5));
    };
    run(&mut rt, "p.pause()");
    std::thread::sleep(Duration::from_millis(60));
    rt.tick_media_only();
    run(&mut rt, "var initial=p.getVideoPlaybackQuality()");
    rt.note_video_submission_gap(serial - 3, serial);
    rt.note_video_submission_gap(serial - 3, serial); // duplicate
    rt.note_video_submission_gap(serial + 1, serial + 100); // future
    rt.note_video_submission_gap(serial + (1 << 40), serial + (1 << 40) + 4);
    assert_eq!(
        run(
            &mut rt,
            r#"
            var now=p.getVideoPlaybackQuality();
            [now.totalVideoFrames===initial.totalVideoFrames,
             now.droppedVideoFrames-initial.droppedVideoFrames,
             p.webkitDroppedFrameCount===now.droppedVideoFrames].join('|')
            "#
        ),
        "true|2|true"
    );
    run(&mut rt, "p.currentTime=2.5");
    wait(&mut rt, "!p.seeking && p.currentTime===2.5");
    let sought = rt.active_video_nv12_nodes()[0].1.serial;
    rt.note_video_submission_gap(serial - 1, sought);
    assert_eq!(
        run(&mut rt, "p.getVideoPlaybackQuality().droppedVideoFrames-now.droppedVideoFrames"),
        "0"
    );
    run(&mut rt, "p.removeAttribute('src');p.load()");
    rt.note_video_submission_gap(serial, sought + 2);
    assert_eq!(run(&mut rt, "p.getVideoPlaybackQuality().droppedVideoFrames"), "0");
}

#[test]
#[ignore = "WPT media/movie_5.mp4 and Windows platform video decoder"]
fn video_callback_publishes_its_canvas_on_a_media_only_tick() {
    let path =
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join("movie_5.mp4");
    let body = base64::encode(&std::fs::read(path).unwrap());
    let mut rt = runtime(&format!(
        r#"<video id="p" muted src="data:video/mp4;base64,{body}"></video>
           <canvas id="c" width="4" height="2"></canvas>"#
    ));
    run(
        &mut rt,
        r##"
        var x=c.getContext("2d"), callbacks=0;
        p.requestVideoFrameCallback((now,meta)=>{
            callbacks++;
            x.fillStyle="#ff0000";x.fillRect(0,0,2,1);
            x.drawImage(c,0,0,2,1,2,0,2,1);
            x.fillStyle="#00ff00";x.fillRect(0,1,4,1);
        });
        "##,
    );
    rt.canvas_dirty = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rt.canvas_dirty {
        rt.tick_media_only();
        assert!(Instant::now() < deadline, "video callback not delivered");
        std::thread::sleep(Duration::from_millis(4));
    }
    // No script or normal timer tick between the callback and the DOM read.
    let c = rt.doc.get_element_by_id("c").unwrap();
    let rgba = &rt.doc.canvas_surfaces[&c].rgba;
    assert_eq!(&rgba[..16], [255, 0, 0, 255].repeat(4));
    assert_eq!(&rgba[16..], [0, 255, 0, 255].repeat(4));
    assert_eq!(run(&mut rt, "callbacks"), "1");
}

#[test]
#[ignore = "WPT media/movie_5.mp4 and Windows platform video decoder"]
fn video_quality_excludes_lookahead_and_unshown_seek_preroll() {
    let path =
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join("movie_5.mp4");
    let body = base64::encode(&std::fs::read(path).unwrap());
    let mut rt = runtime(&format!(
        r#"<video id="p" muted src="data:video/mp4;base64,{body}"></video>"#
    ));
    run(
        &mut rt,
        "var meta=null; p.requestVideoFrameCallback((now,m)=>meta=m)",
    );
    wait(&mut rt, "meta!==null && p.paused");
    assert_eq!(
        run(
            &mut rt,
            "[meta.presentedFrames,p.getVideoPlaybackQuality().totalVideoFrames].join('|')"
        ),
        "1|1"
    );
    run(
        &mut rt,
        "meta=null;p.requestVideoFrameCallback((now,m)=>meta=m);p.currentTime=2.5",
    );
    wait(&mut rt, "meta!==null && !p.seeking && p.paused");
    assert_eq!(
        run(
            &mut rt,
            "var q=p.getVideoPlaybackQuality();[meta.presentedFrames,q.totalVideoFrames,q.droppedVideoFrames,Math.abs(meta.mediaTime-2.5)<.05].join('|')"
        ),
        "2|2|0|true"
    );
}

#[test]
fn media_source_attachment_events_readonly_and_revoke() {
    let mut rt = runtime("<video id=p muted preload=none></video>");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var ms=new MediaSource(), url=URL.createObjectURL(ms), steps=[], bad="";
        ms.onsourceopen=()=>steps.push('open');ms.onsourceclose=()=>steps.push('close');
        ms.readyState='fake';
        try{ms.endOfStream()}catch(e){bad=e.name}
        p.src=url;[ms instanceof EventTarget,ms instanceof MediaSource,ms.readyState,
            isNaN(ms.duration),ms.sourceBuffers.length,bad,MediaSource.isTypeSupported("video/foo"),
            MediaSource.isTypeSupported("audio/wav")].join('|')
    "#
        ),
        "true|true|closed|true|0|InvalidStateError|false|false"
    );
    wait(&mut rt, "steps.join(',')==='open'");
    rt.collect_garbage();
    assert_eq!(
        run(
            &mut rt,
            r#"
        URL.revokeObjectURL(url);ms.duration=Infinity;ms.setLiveSeekableRange(1,9);
        var invalid="";try{ms.setLiveSeekableRange(2,1)}catch(e){invalid=e.name}
        [ms.readyState,p.duration,p.seekable.start(0),p.seekable.end(0),invalid].join('|')
    "#
        ),
        "open|Infinity|1|9|TypeError"
    );
    run(&mut rt, "p.removeAttribute('src');p.load()");
    wait(&mut rt, "steps.join(',')==='open,close'");
    assert_eq!(
        run(&mut rt, "[ms.readyState,isNaN(ms.duration)].join('|')"),
        "closed|true"
    );
}
#[test]
#[cfg(windows)]
fn media_source_abort_remove_and_append_error() {
    let mut rt = runtime("<video id=p muted></video>");
    run(
        &mut rt,
        "var ms=new MediaSource(), events=[];p.src=URL.createObjectURL(ms)",
    );
    wait(&mut rt, "ms.readyState==='open'");
    assert_eq!(
        run(
            &mut rt,
            r#"
        var sb=ms.addSourceBuffer('video/mp4;codecs="avc1.42E01E"'), orig=ms.sourceBuffers;
        for(let ty of ['updatestart','abort','update','updateend','error'])sb.addEventListener(ty,()=>events.push(ty));
        sb.mode='sequence';sb.appendWindowStart=2;sb.appendWindowEnd=5;sb.timestampOffset=1.5;
        var before=[sb.mode,sb.appendWindowStart,sb.appendWindowEnd,sb.timestampOffset].join(',');
        sb.appendBuffer(new Uint8Array([1,2,3]));var double="";
        try{sb.appendBuffer(new Uint8Array(1))}catch(e){double=e.name}
        sb.abort();
        [before,double,sb.appendWindowStart,sb.appendWindowEnd,sb.updating,sb===orig[0],orig.length].join('|')
    "#
        ),
        "sequence,2,5,1.5|InvalidStateError|0|Infinity|false|true|1"
    );
    wait(&mut rt, "events.join(',')==='updatestart,abort,updateend'");
    assert_eq!(
        run(
            &mut rt,
            r#"
        ms.removeSourceBuffer(sb);var removed="";
        try{sb.appendBuffer(new Uint8Array(1))}catch(e){removed=e.name}
        [orig===ms.sourceBuffers,orig.length,removed].join('|')
    "#
        ),
        "true|0|InvalidStateError"
    );
    run(
        &mut rt,
        "sb=ms.addSourceBuffer('video/mp4');events=[];sb.onerror=()=>events.push('error');sb.onupdateend=()=>events.push('end');sb.appendBuffer(new Uint8Array(8))",
    );
    wait(
        &mut rt,
        "events.join(',')==='error,end' && p.error && p.error.code===3",
    );
}
#[test]
#[cfg(windows)]
fn media_source_mode_and_timestamp_offset_preserve_webidl_values() {
    // WPT media-source/mediasource-sourcebuffer-mode.html and
    // media-source/mediasource-timestamp-offset.html.
    let mut rt = runtime("<video id=p muted></video>");
    run(&mut rt, "var ms=new MediaSource();p.src=URL.createObjectURL(ms)");
    wait(&mut rt, "ms.readyState==='open'");
    assert_eq!(run(&mut rt, r#"
        var sb=ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"'), bad=[];
        sb.mode='sequence';
        for(var mode of ['unknown',null,'','Segments']){
            try { sb.mode=mode; } catch(e) { bad.push(e.name); }
        }
        var untouched=sb.mode;
        sb.mode='segments';
        sb.timestampOffset=10.123456789;
        sb.appendWindowStart=1.123456789;
        sb.appendWindowEnd=12.987654321;
        [bad.length,untouched,sb.timestampOffset===10.123456789,
         sb.appendWindowStart===1.123456789,sb.appendWindowEnd===12.987654321].join()
    "#), "0,sequence,true,true,true");
}

#[test]
#[ignore = "Requires WPT AVC fMP4 and a Windows decoder"]
fn media_source_play_while_seeking_an_empty_range_reports_waiting_then_recovers() {
    // WPT media-source/mediasource-seek-unbuffered-readystate.html.
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let mut rt = runtime("<video id=p muted></video>");
    set_bytes(&mut rt, "segment",
        std::fs::read(base.join("test-v-128k-320x240-30fps-10kfr.mp4")).unwrap());
    run(&mut rt, r#"
        var ms=new MediaSource(), sb, log=[], resolved=false;
        ms.onsourceopen=()=>{
            sb=ms.addSourceBuffer('video/mp4; codecs="avc1.4d401e"');
            sb.mode='sequence'; sb.appendBuffer(segment);
        };
        p.src=URL.createObjectURL(ms)
    "#);
    wait(&mut rt, "p.readyState===4 && !sb.updating");
    run(&mut rt, r#"
        ms.duration=12; p.currentTime=6;
        var settled=false;setTimeout(()=>settled=true,80);
    "#);
    wait(&mut rt, "settled && p.seeking && p.readyState===1");
    run(&mut rt, r#"
        p.onwaiting=()=>log.push('waiting');
        p.onplaying=()=>log.push('playing');
        p.onseeked=()=>log.push(p.readyState>=2?'seeked':'early');
        p.play().then(()=>{resolved=true;log.push('resolved')});
    "#);
    rt.tick_timers_and_raf();
    assert_eq!(run(&mut rt, "[p.seeking,p.readyState,resolved,log.join()].join('|')"),
        "true|1|false|waiting");
    run(&mut rt, "sb.timestampOffset=6; sb.appendBuffer(segment)");
    wait(&mut rt, "resolved && !p.seeking && p.currentTime>6");
    assert_eq!(run(&mut rt, r#"
        [log.filter(x=>x==='waiting').length,log.includes('seeked'),!log.includes('early'),
         log.indexOf('playing')>=0 && log.indexOf('playing')<log.indexOf('resolved')].join()
    "#), "1,true,true,true");
}

fn set_bytes(rt: &mut JsRuntime, name: &str, data: Vec<u8>) {
    use ferrum_js::{JsVal, value::ObjectKind};
    let obj = rt.alloc_obj(
        None,
        ObjectKind::ArrayBuffer(data.into()),
    );
    rt.set_global(name, JsVal::Object(obj));
}
#[test]
#[ignore = "Requires WPT media-source/mp4/test.mp4 and system codecs"]
fn media_source_append_metadata_remove_and_play() {
    let path =
        std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap()).join("test.mp4");
    let data = std::fs::read(path).unwrap();
    let first = data.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let mut rt = runtime("<video id=p muted></video>");
    set_bytes(&mut rt, "init", data[..first].to_vec());
    set_bytes(&mut rt, "payload", data[first..].to_vec());
    run(
        &mut rt,
        r#"
        var ms=new MediaSource(),sb,done=0,seen=[],metas=0,loaded=0;
        ms.onsourceopen=function(){
            URL.revokeObjectURL(p.src);
            if(sb)return;
            sb=ms.addSourceBuffer('video/mp4; codecs="mp4a.40.2,avc1.4d400d"');
            sb.onupdateend=()=>done++;
            sb.onerror=()=>seen.push('bad');
            sb.appendBuffer(init);
        };
        p.onloadedmetadata=()=>metas++;
        p.onloadeddata=()=>loaded++;
        p.src=URL.createObjectURL(ms);
    "#,
    );
    wait(&mut rt, "done===1 && metas===1");
    assert_eq!(
        run(
            &mut rt,
            "[p.videoWidth,p.videoHeight,p.readyState,sb.buffered.length,ms.activeSourceBuffers.length].join('|')"
        ),
        "400|300|1|0|1"
    );
    run(
        &mut rt,
        "sb.appendBuffer(new Uint8Array(payload));var playing=false;p.play().then(()=>playing=true)",
    );
    rt.collect_garbage();
    wait(&mut rt, "done===2 && playing && p.currentTime>0.03");
    let cache = rt.http_client.cache.clone();
    let stats = cache.stats();
    assert_eq!(stats.mse_appended, data.len() as u64);
    assert!(stats.mse_retained > 100000);
    assert_eq!(
        run(
            &mut rt,
            r#"
        p.pause();ms.endOfStream();
        [ms.readyState,metas,loaded,p.duration>6,p.buffered.length,p.buffered.end(0)>6,seen.length].join('|')
    "#
        ),
        "ended|1|1|true|1|true|0"
    );
    run(&mut rt, "p.currentTime=2.5");
    wait(&mut rt, "!p.seeking && p.currentTime===2.5");
    run(&mut rt, "sb.remove(3,Infinity)");
    wait(&mut rt, "done===3 && !sb.updating");
    assert_eq!(
        run(
            &mut rt,
            "[sb.buffered.end(0)<3.1,ms.readyState,p.paused].join('|')"
        ),
        "true|open|true"
    );
    let retained = cache.stats().mse_retained;
    assert!(retained > 0 && retained < stats.mse_retained);
    cache.clear();
    assert_eq!(cache.stats().mse_retained, retained);
    assert_eq!(cache.stats().mse_appended, 0);
    drop(rt);
    assert_eq!(cache.stats().mse_retained, 0);
}

#[test]
#[ignore = "Requires WPT AVC fMP4 and a Windows decoder"]
fn media_source_can_seek_beyond_buffer_and_signals_a_short_refill_margin() {
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let mut rt = runtime("<video id=p muted></video>");
    set_bytes(
        &mut rt,
        "clip",
        std::fs::read(base.join("test-v-128k-320x240-30fps-10kfr.mp4")).unwrap(),
    );
    run(
        &mut rt,
        r#"
        var ms=new MediaSource(), sb, enough=0;
        p.oncanplaythrough=()=>enough++;
        ms.onsourceopen=()=>{
            sb=ms.addSourceBuffer('video/mp4; codecs="avc1.4d401e"');
            sb.mode='sequence';
            sb.appendBuffer(clip);
        };
        p.src=URL.createObjectURL(ms);
    "#,
    );
    wait(&mut rt, "p.readyState===4 && enough===1");
    run(&mut rt, "p.currentTime=1.78");
    wait(&mut rt, "!p.seeking && p.readyState===3");
    assert_eq!(
        run(
            &mut rt,
            "ms.duration=10; p.currentTime=7; [p.duration,p.currentTime,p.seeking,p.readyState].join('|')"
        ),
        "10|7|true|1"
    );
    assert_eq!(
        run(
            &mut rt,
            "ms.duration=Infinity; ms.setLiveSeekableRange(0,30); p.currentTime=25; [p.currentTime,p.readyState].join('|')"
        ),
        "25|1"
    );
    assert_eq!(run(&mut rt, "p.currentTime=40; p.currentTime"), "30");
    assert_eq!(
        run(&mut rt, "p.currentTime=p.buffered.end(0); p.readyState"),
        "2"
    );
    run(&mut rt, "p.playbackRate=2; p.currentTime=1.25");
    wait(&mut rt, "!p.seeking && p.readyState===3");
    run(&mut rt, "p.playbackRate=1");
    wait(&mut rt, "p.readyState===4 && enough===2");
    run(&mut rt, "ms.endOfStream(); p.currentTime=1.9");
    wait(&mut rt, "!p.seeking && p.currentTime===1.9 && p.readyState===4");
}

#[test]
#[ignore = "Requires WPT AVC test-v-128k-*-30fps-10kfr.mp4 and system codecs"]
fn media_source_resizes_once_per_visible_representation() {
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let mut rt = runtime("<video id=p muted></video>");
    for (id, size) in [("low", "320x240"), ("high", "640x480")] {
        set_bytes(
            &mut rt,
            id,
            std::fs::read(base.join(format!("test-v-128k-{size}-30fps-10kfr.mp4"))).unwrap(),
        );
    }
    run(
        &mut rt,
        r#"
        var ms=new MediaSource(), sb, done=0, errors=0, metadata=0, sizes=[];
        p.onloadedmetadata=()=>metadata++;
        p.onresize=()=>sizes.push(p.videoWidth+'x'+p.videoHeight);
        p.onerror=()=>errors++;
        ms.onsourceopen=()=>{
            sb=ms.addSourceBuffer('video/mp4; codecs="avc1.4d401e"');
            sb.onupdateend=()=>done++;
            sb.onerror=()=>errors++;
            sb.mode='sequence';
            sb.appendBuffer(low);
        };
        p.src=URL.createObjectURL(ms);
    "#,
    );
    wait(&mut rt, "done===1 && p.readyState>=2 && sizes.length===1");
    let video = rt.doc.media_elements[0];
    let first_end = rt.doc.media_surfaces[&video].buffered;
    let _ = rt.take_dirty_media_nodes();
    run(&mut rt, "sb.appendBuffer(high)");
    wait(&mut rt, "done===2");
    let appended_end = rt.doc.media_surfaces[&video].buffered;
    assert!(appended_end > first_end + 1.9);
    assert_eq!(
        run(&mut rt, "p.buffered.end(0)").parse::<f64>().unwrap(),
        appended_end
    );
    assert!(rt.take_dirty_media_nodes().is_empty());
    assert_eq!(
        run(
            &mut rt,
            "[p.videoWidth,sizes.length,metadata,errors].join('|')"
        ),
        "320|1|1|0"
    );
    run(&mut rt, "ms.endOfStream();p.currentTime=2.5");
    wait(
        &mut rt,
        "!p.seeking && p.videoWidth===640 && sizes.length>=2",
    );
    run(&mut rt, "p.currentTime=0.7");
    wait(
        &mut rt,
        "!p.seeking && p.videoWidth===320 && sizes.length>=3",
    );
    assert_eq!(
        run(&mut rt, "[sizes.join(','),metadata,errors].join('|')"),
        "320x240,640x480,320x240|1|0"
    );
}

#[test]
fn empty_src_error_recovers_on_set_attribute() {
    let mut rt = runtime("<!doctype html><body><audio id='p' src='' muted></audio>");
    run(
        &mut rt,
        "var errs=0, played=0; p.addEventListener('error',()=>errs++);",
    );
    wait(&mut rt, "errs===1 && p.error!==null && p.error.code===4");
    run(
        &mut rt,
        &format!(
            "p.setAttribute('src','data:audio/wav;base64,{}'); p.play().then(()=>played=1);",
            base64::encode(&wav())
        ),
    );
    wait(&mut rt, "played===1 && p.error===null && p.currentTime>0.03");
    assert_eq!(
        run(&mut rt, "[errs,p.error===null,p.paused,p.readyState].join('|')"),
        "1|true|false|4"
    );
}

#[test]
#[ignore = "Requires WPT AVC/AAC MP4 fixtures in FERRUM_WPT_MEDIA and system codecs"]
fn media_source_thirty_minute_abr_eviction_seek_and_controls() {
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let mut rt = runtime("<video id=p muted></video>");
    let low = std::fs::read(base.join("test-v-128k-320x240-30fps-10kfr.mp4")).unwrap();
    let high = std::fs::read(base.join("test-v-128k-640x480-30fps-10kfr.mp4")).unwrap();
    let aud = std::fs::read(base.join("test-a-128k-44100Hz-1ch.mp4")).unwrap();
    set_bytes(&mut rt, "lowSeg", low);
    set_bytes(&mut rt, "highSeg", high);
    set_bytes(&mut rt, "audSeg", aud);

    let pump = |rt: &mut JsRuntime, cond: &str, max_secs: u64, sleep_ms: u64| {
        let end = Instant::now() + Duration::from_secs(max_secs);
        loop {
            rt.tick_timers_and_raf();
            if run(rt, cond) == "true" {
                break;
            }
            assert!(
                Instant::now() < end,
                "timeout on {cond}; state={} console={:?}",
                run(
                    rt,
                    "[window.phase,window.segCount,window.vEnd,window.aEnd,p.currentTime,p.videoWidth,p.videoHeight,window.errors,p.error&&p.error.code].join('|')"
                ),
                rt.console
            );
            if sleep_ms > 0 {
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
        }
    };

    run(
        &mut rt,
        r#"
        window.ms = new MediaSource();
        window.vsb = null;
        window.asb = null;
        window.vDone = 0;
        window.aDone = 0;
        window.errors = 0;
        window.sizes = [];
        window.phase = 'init';
        window.segCount = 0;
        window.vEnd = 0;
        window.aEnd = 0;
        p.onresize = () => sizes.push(p.videoWidth + 'x' + p.videoHeight);
        p.onerror = () => errors++;
        ms.onsourceopen = () => {
            if (vsb) return;
            vsb = ms.addSourceBuffer('video/mp4; codecs="avc1.4d401e"');
            asb = ms.addSourceBuffer('audio/mp4; codecs="mp4a.40.2"');
            vsb.mode = 'sequence';
            asb.mode = 'sequence';
            vsb.onerror = () => errors++;
            asb.onerror = () => errors++;
            vsb.onupdateend = () => {
                vDone++;
                if (vsb.buffered.length > 0) vEnd = vsb.buffered.end(vsb.buffered.length - 1);
            };
            asb.onupdateend = () => {
                aDone++;
                if (asb.buffered.length > 0) aEnd = asb.buffered.end(asb.buffered.length - 1);
            };
            vsb.appendBuffer(lowSeg);
            asb.appendBuffer(audSeg);
        };
        p.src = URL.createObjectURL(ms);
    "#,
    );
    pump(&mut rt, "vDone===1 && aDone===1 && p.readyState>=2 && p.videoWidth===320", 10, 5);

    // Switch quality to 640x480 and exercise playback controls (play/pause/mute/volume/rate).
    run(
        &mut rt,
        r#"
        phase = 'controls';
        vsb.appendBuffer(highSeg);
        asb.appendBuffer(audSeg);
    "#,
    );
    pump(&mut rt, "vDone===2 && aDone===2", 10, 0);
    run(
        &mut rt,
        r#"
        window.played = false;
        p.muted = false;
        p.volume = 0.5;
        p.muted = true;
        p.playbackRate = 1.5;
        p.currentTime = 2.4;
        p.play().then(() => played = true);
    "#,
    );
    pump(&mut rt, "played && !p.seeking && p.videoWidth===640 && p.currentTime>=2.45", 10, 5);
    run(&mut rt, "p.pause(); window.pausedAt = p.currentTime;");
    std::thread::sleep(Duration::from_millis(40));
    rt.tick_timers_and_raf();
    assert_eq!(
        run(
            &mut rt,
            "[p.paused, p.muted, p.volume, p.playbackRate, Math.abs(p.currentTime - pausedAt) < 0.05, sizes.includes('320x240'), sizes.includes('640x480'), errors].join('|')"
        ),
        "true|true|0.5|1.5|true|true|true|0"
    );

    // Stream 920+ segments (~30+ minute timeline) with periodic ABR switches and sliding-window eviction.
    run(
        &mut rt,
        r#"
        phase = 'stream30m';
        window.segCount = 2;
        window.streamDone = false;
        window.targetEnd = 1810;
        function pumpPair() {
            if (errors > 0) { streamDone = true; return; }
            if (vsb.updating || asb.updating) return;
            if (segCount >= 920 && vEnd >= targetEnd && aEnd >= targetEnd) {
                streamDone = true;
                return;
            }
            if (segCount >= 1200) {
                streamDone = true;
                return;
            }
            if (segCount > 25 && segCount % 20 === 0) {
                let vStart = vsb.buffered.length ? vsb.buffered.start(0) : 0;
                let aStart = asb.buffered.length ? asb.buffered.start(0) : 0;
                let vCut = vEnd - 45;
                let aCut = aEnd - 45;
                if (vCut > vStart + 10 && aCut > aStart + 10) {
                    vsb.remove(0, vCut);
                    asb.remove(0, aCut);
                    return;
                }
            }
            let useHigh = Math.floor(segCount / 45) % 2 === 1;
            segCount++;
            vsb.appendBuffer(useHigh ? highSeg : lowSeg);
            asb.appendBuffer(audSeg);
        }
        vsb.onupdateend = () => {
            vDone++;
            if (vsb.buffered.length > 0) vEnd = vsb.buffered.end(vsb.buffered.length - 1);
            pumpPair();
        };
        asb.onupdateend = () => {
            aDone++;
            if (asb.buffered.length > 0) aEnd = asb.buffered.end(asb.buffered.length - 1);
            pumpPair();
        };
        pumpPair();
    "#,
    );
    pump(&mut rt, "streamDone", 60, 0);

    let cache = rt.http_client.cache.clone();
    let stats = cache.stats();
    let summary = run(
        &mut rt,
        "[segCount, Math.round(vEnd), Math.round(aEnd), errors].join('|')",
    );
    assert_eq!(run(&mut rt, "errors"), "0", "MSE errors during 30m stream: {summary}");
    assert!(
        run(&mut rt, "vEnd >= 1800 && aEnd >= 1800") == "true",
        "expected >= 1800s timeline, got {summary}"
    );
    assert!(
        stats.mse_appended > 25 * 1024 * 1024,
        "expected mse_appended > 25 MiB, got {} ({summary})",
        stats.mse_appended
    );
    assert!(
        stats.mse_retained < 4 * 1024 * 1024,
        "expected mse_retained < 4 MiB after eviction, got {} ({summary})",
        stats.mse_retained
    );

    // Seek into evicted unbuffered range (t = 900s), re-append segments there, and resume playback.
    run(
        &mut rt,
        r#"
        phase = 'seek900';
        window.seekAppended = 0;
        vsb.onupdateend = () => { seekAppended++; };
        asb.onupdateend = () => { seekAppended++; };
        vsb.mode = 'segments';
        asb.mode = 'segments';
        vsb.timestampOffset = 900.0;
        asb.timestampOffset = 900.0;
        p.currentTime = 900.0;
        vsb.appendBuffer(highSeg);
        asb.appendBuffer(audSeg);
    "#,
    );
    pump(&mut rt, "seekAppended===2", 10, 0);
    run(&mut rt, "window.resumed=false; p.play().then(()=>resumed=true);");
    pump(
        &mut rt,
        "resumed && !p.seeking && p.currentTime>=900.03 && errors===0",
        10,
        5,
    );

    println!(
        "MSE 30m ABR stats: summary={summary} appended={} MiB retained={} KiB",
        stats.mse_appended / (1024 * 1024),
        stats.mse_retained / 1024
    );

    drop(rt);
    assert_eq!(cache.stats().mse_retained, 0);
}

#[test]
fn no_controls_media_skips_20hz_repaints_and_note_user_input_unlocks_autoplay() {
    let url = format!("data:audio/wav;base64,{}", base64::encode(&wav()));

    // 1. `<video>` without `controls` (like YouTube's custom HTML player) must NOT
    //    trigger 20 Hz full-page repaints solely from currentTime advancing.
    let mut rt = runtime(&format!(
        "<!doctype html><body><video id='v' muted src='{url}'></video>"
    ));
    run(&mut rt, "var ready=0; v.play().then(()=>ready=1);");
    wait(&mut rt, "ready===1 && v.currentTime>0.05");
    // Drain initial startup events/mutations cleanly.
    rt.dom_mutated = false;
    rt.tick_timers_and_raf();
    let mut repaints = 0usize;
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(25));
        if rt.tick_timers_and_raf() {
            repaints += 1;
        }
    }
    assert_eq!(
        repaints, 0,
        "media without controls should not trigger redundant repaints on time ticks"
    );

    // 2. `<audio controls>` DOES repaint when time advances >= 50 ms so the native scrubber moves.
    let mut ctrl_rt = runtime(&format!(
        "<!doctype html><body><audio id='a' controls muted src='{url}'></audio>"
    ));
    run(&mut ctrl_rt, "var ready=0; a.play().then(()=>ready=1);");
    wait(&mut ctrl_rt, "ready===1 && a.currentTime>0.05");
    let mut ctrl_repaints = 0usize;
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(35));
        if ctrl_rt.tick_timers_and_raf() {
            ctrl_repaints += 1;
        }
    }
    assert!(
        ctrl_repaints >= 2,
        "media with native controls should repaint as playback time advances (got {ctrl_repaints})"
    );

    // 3. Real user input unlocks audible `autoplay` and immediate volume/rate updates.
    let mut auto_rt = runtime("<!doctype html><body>");
    auto_rt.note_user_input();
    run(
        &mut auto_rt,
        &format!(
            "var a=document.createElement('audio'); a.autoplay=true; a.volume=0.25; a.src='{url}'; document.body.appendChild(a);"
        ),
    );
    wait(&mut auto_rt, "!a.paused && a.currentTime>0.03");
    assert_eq!(
        run(&mut auto_rt, "[a.muted, a.volume, a.error===null].join('|')"),
        "false|0.25|true"
    );

    // 4. Verify Phase 4 renderer hooks: `set_media_waker`, `has_playing_media`, `take_dirty_media_nodes`.
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut hook_rt = runtime(&format!(
        "<!doctype html><body><audio id='h' controls muted src='{url}'></audio>"
    ));
    hook_rt.set_media_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    assert!(!hook_rt.has_playing_media());
    run(&mut hook_rt, "var ok=0; h.play().then(()=>ok=1);");
    wait(&mut hook_rt, "ok===1 && h.currentTime>0.05");
    assert!(hook_rt.has_playing_media());
    assert!(wakes.load(Ordering::Relaxed) >= 1, "media waker must fire on readiness/state updates");
    let dirty = hook_rt.take_dirty_media_nodes();
    assert!(!dirty.is_empty(), "media surface update must record dirty node");
    assert!(hook_rt.take_dirty_media_nodes().is_empty());
    run(&mut hook_rt, "h.pause();");
    hook_rt.tick_timers_and_raf();
    assert!(!hook_rt.has_playing_media());
}

#[test]
fn media_error_surfaces_real_ferrum_media_and_mse_diagnostics() {
    // 1. MSE parse failure: invalid MP4 box size surfaces real ferrum_media error with code 3.
    let mut rt = runtime("<video id='p' muted></video>");
    run(
        &mut rt,
        r#"
        var ms = new MediaSource();
        var sb = null;
        var mseErrs = 0;
        p.src = URL.createObjectURL(ms);
        ms.addEventListener('sourceopen', () => {
            sb = ms.addSourceBuffer('video/mp4');
            sb.addEventListener('error', () => mseErrs++);
            // Box header declaring size 3 (< 8 minimum MP4 box size).
            sb.appendBuffer(new Uint8Array([0, 0, 0, 3, 0x66, 0x74, 0x79, 0x70]));
        });
        "#,
    );
    wait(&mut rt, "mseErrs===1 && p.error!==null");
    let mse_state = run(
        &mut rt,
        "[p.error.code, p.error.MEDIA_ERR_ABORTED, p.error.MEDIA_ERR_NETWORK, p.error.MEDIA_ERR_DECODE, p.error.MEDIA_ERR_SRC_NOT_SUPPORTED, p.error.message].join('|')",
    );
    assert_eq!(mse_state, "3|1|2|3|4|Invalid MP4 box size");
    assert!(
        rt.console
            .iter()
            .any(|e| e.text.contains("Invalid MP4 box size")),
        "expected diagnostic warning in console, got {:?}",
        rt.console
    );

    // 2. MSE WebM parse failure: non-WebM bytes surface actual WebM parser error.
    let mut webm_rt = runtime("<video id='p' muted></video>");
    run(
        &mut webm_rt,
        r#"
        var ms = new MediaSource();
        p.src = URL.createObjectURL(ms);
        ms.addEventListener('sourceopen', () => {
            var sb = ms.addSourceBuffer('video/webm');
            sb.appendBuffer(new Uint8Array([0x00, 0x00, 0x00, 0x00]));
        });
        "#,
    );
    wait(&mut webm_rt, "p.error!==null");
    assert_eq!(run(&mut webm_rt, "p.error.code"), "3");
    let webm_msg = run(&mut webm_rt, "p.error.message");
    assert_ne!(webm_msg, "Invalid media segment");
    assert!(!webm_msg.is_empty());

    // 3. Direct playback failure: corrupt data URL surfaces real ferrum_media error with code 4.
    let bad_mp4 = base64::encode(&[0u8, 0, 0, 3, b'f', b't', b'y', b'p']);
    let mut direct_rt = runtime(&format!(
        "<!doctype html><body><video id='p' muted src='data:video/mp4;base64,{bad_mp4}'></video>"
    ));
    wait(&mut direct_rt, "p.error!==null");
    assert_eq!(run(&mut direct_rt, "p.error.code"), "4");
    let direct_msg = run(&mut direct_rt, "p.error.message");
    assert_ne!(direct_msg, "Could not load or decode media");
    assert!(!direct_msg.is_empty(), "expected real ferrum_media error");
    assert!(
        direct_rt
            .console
            .iter()
            .any(|e| e.text.contains(&direct_msg)),
        "expected diagnostic warning in console, got {:?}",
        direct_rt.console
    );

    // 4. Direct open failure: unsupported URL scheme surfaces real error with code 4.
    let mut scheme_rt = runtime("<!doctype html><body><audio id='p' muted src='ftp://example.invalid/a.wav'></audio>");
    wait(&mut scheme_rt, "p.error!==null");
    assert_eq!(
        run(&mut scheme_rt, "[p.error.code, p.error.message].join('|')"),
        "4|Unavailable URL"
    );
}

#[test]
fn media_error_hides_diagnostics_for_cross_origin_tainted_init_failures() {
    let corrupt_mp4: Vec<u8> = vec![0, 0, 0, 3, b'f', b't', b'y', b'p'];

    // Cross-origin server (3 requests: no-CORS direct, redirect target, CORS-enabled).
    let body_cross = corrupt_mp4.clone();
    let (cross_base, cross_handle) = common::server_bytes(3, move |head, _| {
        let mut resp = if head.starts_with("GET /cors.mp4 ") {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_cross.len()
            )
            .into_bytes()
        } else {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_cross.len()
            )
            .into_bytes()
        };
        resp.extend_from_slice(&body_cross);
        resp
    });

    // Same-origin server (2 requests: direct corrupt MP4 + redirect to cross-origin no-CORS).
    let body_same = corrupt_mp4.clone();
    let redirect_target = format!("{cross_base}/redirected.mp4");
    let (same_base, same_handle) = common::server_bytes(2, move |head, _| {
        if head.starts_with("GET /redir.mp4 ") {
            format!(
                "HTTP/1.1 302 Found\r\nLocation: {redirect_target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        } else {
            let mut resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body_same.len()
            )
            .into_bytes();
            resp.extend_from_slice(&body_same);
            resp
        }
    });

    let page_url = Url::parse(&format!("{same_base}/page.html")).unwrap();

    // 1. Same-origin corrupt MP4 surfaces real diagnostic.
    let mut rt_same = JsRuntime::new(
        parse_html("<!doctype html><body><video id='p' muted src='/same.mp4'></video>"),
        page_url.clone(),
        HttpClient::new(),
    );
    wait(&mut rt_same, "p.error!==null");
    assert_eq!(
        run(&mut rt_same, "[p.error.code, p.error.message].join('|')"),
        "4|Invalid MP4 box size"
    );

    // 2. Cross-origin no-CORS corrupt MP4 must NOT leak init-parse diagnostic.
    let mut rt_cross = JsRuntime::new(
        parse_html(&format!(
            "<!doctype html><body><video id='p' muted src='{cross_base}/nocors.mp4'></video>"
        )),
        page_url.clone(),
        HttpClient::new(),
    );
    wait(&mut rt_cross, "p.error!==null");
    assert_eq!(
        run(&mut rt_cross, "[p.error.code, p.error.message].join('|')"),
        "4|Could not load or decode media"
    );

    // 3. Same-origin redirect to cross-origin no-CORS must also stay tainted on init failure.
    let mut rt_redir = JsRuntime::new(
        parse_html("<!doctype html><body><video id='p' muted src='/redir.mp4'></video>"),
        page_url.clone(),
        HttpClient::new(),
    );
    wait(&mut rt_redir, "p.error!==null");
    assert_eq!(
        run(&mut rt_redir, "[p.error.code, p.error.message].join('|')"),
        "4|Could not load or decode media"
    );

    // 4. Cross-origin WITH CORS (ACAO: *) surfaces real diagnostic.
    let mut rt_cors = JsRuntime::new(
        parse_html(&format!(
            "<!doctype html><body><video id='p' muted crossorigin='anonymous' src='{cross_base}/cors.mp4'></video>"
        )),
        page_url,
        HttpClient::new(),
    );
    wait(&mut rt_cors, "p.error!==null");
    assert_eq!(
        run(&mut rt_cors, "[p.error.code, p.error.message].join('|')"),
        "4|Invalid MP4 box size"
    );

    same_handle.join().unwrap();
    cross_handle.join().unwrap();
}

#[test]
fn preload_none_selects_source_and_explicit_load_reloads_media() {
    let first = base64::encode(&wav());
    let mut second_bytes = wav();
    *second_bytes.last_mut().unwrap() = 1;
    let second = base64::encode(&second_bytes);
    let mut rt = runtime(&format!(
        "<!doctype html><body><audio id=p muted preload=none><source id=s src=\"data:audio/wav;base64,{first}\"></audio>"
    ));
    rt.tick_timers_and_raf();
    assert_eq!(
        run(
            &mut rt,
            "[p.currentSrc.startsWith('data:audio/wav'),p.networkState,p.readyState,p.paused].join('|')"
        ),
        "true|1|0|true"
    );
    run(
        &mut rt,
        "var ev=[];for(let n of ['loadstart','abort','emptied','loadedmetadata','loadeddata','canplay','ratechange','suspend'])p.addEventListener(n,()=>ev.push(n));",
    );
    run(&mut rt, "p.load()");
    wait(&mut rt, "p.readyState===4 && !isNaN(p.duration)");
    assert_eq!(
        run(
            &mut rt,
            "[ev.includes('abort'),ev.includes('emptied'),ev.includes('loadstart'),ev.includes('loadedmetadata'),ev.includes('loadeddata'),ev.includes('canplay')].join('|')"
        ),
        "true|true|true|true|true|true"
    );
    run(
        &mut rt,
        &format!(
            "p.playbackRate=2;s.src='data:audio/wav;base64,{second}';ev=[];p.load()"
        ),
    );
    wait(
        &mut rt,
        &format!("p.readyState===4 && p.currentSrc.indexOf('{second}')>=0 && p.playbackRate===1"),
    );
    assert_eq!(
        run(
            &mut rt,
            "[ev.includes('abort'),ev.includes('emptied'),ev.includes('ratechange'),ev.includes('loadstart')].join('|')"
        ),
        "true|true|true|true"
    );
}

#[test]
fn media_idl_width_height_volume_tracks_and_text_coercion_follow_chrome_159() {
    let mut rt = runtime(
        "<!doctype html><body><video id=a></video><video id=b width=100 height=50></video>",
    );
    assert_eq!(run(&mut rt, "[a.width,a.height,b.width,b.height].join('|')"), "0|0|100|50");
    assert_eq!(
        run(
            &mut rt,
            r#"
            var dims=[];
            for(let v of ['640px',' 42','-5','+7','12abc','2147483647','2147483648','4294967295','','0x10','64.5px']){
              let e=document.createElement('video');e.setAttribute('width',v);dims.push(e.width);
            }
            dims.join('|')
            "#
        ),
        "640|42|0|7|12|2147483647|0|0|0|0|64"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
            a.volume=0.9;
            var list=a.textTracks, changed=0;
            list.addEventListener('change',()=>changed++);
            list.dispatchEvent(new Event('change'));
            [a.volume,list instanceof TextTrackList,list instanceof EventTarget,changed,
             typeof list.addEventListener,typeof list.removeEventListener,typeof list.dispatchEvent,
             list===a.textTracks,list.length,
             Object.prototype.toString.call(list),list.item(0)===null,
             list.getTrackById('x')===null,typeof a.audioTracks,typeof a.videoTracks].join('|')
            "#
        ),
        "0.9|true|true|1|function|function|function|true|0|[object TextTrackList]|true|true|undefined|undefined"
    );
    assert_eq!(
        run(
            &mut rt,
            r#"
            var d=document.createElement('div');d.textContent='x';d.textContent=undefined;
            var t=document.createTextNode('x');t.data=undefined;
            var n=document.createTextNode('x');n.nodeValue=undefined;
            [d.textContent,d.childNodes.length,t.data,n.nodeValue].join('|')
            "#
        ),
        "|0|undefined|"
    );
}

#[test]
fn seek_reports_seeked_before_canplay_and_canplaythrough_like_chrome_159() {
    let mut rt = runtime("<!doctype html><body><audio id=p muted></audio>");
    run(
        &mut rt,
        &format!(
            "p.src='data:audio/wav;base64,{}'; var ev=[]; for(let n of ['seeking','seeked','canplay','canplaythrough']) p.addEventListener(n,()=>ev.push(n));",
            base64::encode(&wav())
        ),
    );
    wait(&mut rt, "p.readyState===4");
    run(&mut rt, "ev=[]; p.currentTime=0.5");
    wait(&mut rt, "!p.seeking && ev.includes('canplaythrough')");
    assert_eq!(run(&mut rt, "ev.join('|')"), "seeking|seeked|canplay|canplaythrough");
}

#[test]
fn deferred_source_change_keeps_pending_play_intent() {
    let first = base64::encode(&wav());
    let mut second_bytes = wav();
    *second_bytes.last_mut().unwrap() = 1;
    let second = base64::encode(&second_bytes);
    let mut rt = runtime(&format!(
        "<!doctype html><body><audio id=p muted preload=none><source id=s src=\"data:audio/wav;base64,{first}\"></audio>"
    ));
    rt.tick_timers_and_raf();
    assert_eq!(
        run(&mut rt, &format!("p.currentSrc.indexOf('{first}')>=0")),
        "true"
    );
    run(
        &mut rt,
        &format!(
            "s.src='data:audio/wav;base64,{second}'; var done=''; p.play().then(()=>done='resolved',e=>done=e.name)"
        ),
    );
    wait(
        &mut rt,
        &format!(
            "done==='resolved' && p.currentSrc.indexOf('{second}')>=0 && !p.paused && p.currentTime>0.02"
        ),
    );
}

#[test]
fn error_recovery_reports_emptied_without_abort_like_chrome_159() {
    let bad = base64::encode(&[0u8, 0, 0, 3, b'f', b't', b'y', b'p']);
    let mut rt = runtime("<!doctype html><body><audio id=p muted preload=none></audio>");
    run(
        &mut rt,
        &format!("p.src='data:video/mp4;base64,{bad}'; p.load()"),
    );
    wait(&mut rt, "p.error!==null && p.error.code===4");
    run(
        &mut rt,
        "var ev=[]; for(let n of ['loadstart','emptied','abort','error']) p.addEventListener(n,()=>ev.push(n)); p.load()",
    );
    wait(&mut rt, "ev.includes('error')");
    assert_eq!(
        run(&mut rt, "[ev.includes('emptied'),ev.includes('loadstart'),ev.includes('abort'),ev.join('|')].join('|')"),
        "true|true|false|emptied|loadstart|error"
    );
    run(&mut rt, "ev=[]; p.addEventListener('loadedmetadata',()=>ev.push('loadedmetadata'))");
    run(
        &mut rt,
        &format!("p.src='data:audio/wav;base64,{}'", base64::encode(&wav())),
    );
    wait(&mut rt, "p.readyState===4 && ev.includes('loadedmetadata')");
    assert_eq!(
        run(&mut rt, "[ev.includes('emptied'),ev.includes('loadstart'),ev.includes('abort')].join('|')"),
        "true|true|false"
    );
}
