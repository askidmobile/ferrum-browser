//! Integration tests for W3C Media Capabilities (`decodingInfo`), Web Audio
//! (`OfflineAudioContext`, `AudioBuffer.getChannelData()` `Float32Array`),
//! UA-CH (`NavigatorUAData.getHighEntropyValues`), W3C Media Session
//! (`navigator.mediaSession`, `MediaMetadata`), and `JsRuntime::set_net_waker`.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

mod common;
use common::{response, server};

fn page(url: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html("<!doctype html><body><video id=v></video></body>"),
        Url::parse(url).unwrap(),
        HttpClient::new(),
    )
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let val = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("script failed: {e}; console={:?}", rt.console));
    rt.val_to_string(&val)
}

fn wait_decode(rt: &mut JsRuntime, condition: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while eval(rt, condition) != "true" {
        assert!(Instant::now() < deadline, "decode timed out: {:?}", rt.console);
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(2));
    }
}

const WAVE_HELPER: &str = r#"
    function wave(rate, channels, data) {
        const b = new ArrayBuffer(44 + 2 * data.length), d = new DataView(b);
        d.setUint32(0, 0x52494646); d.setUint32(4, b.byteLength-8, true);
        d.setUint32(8, 0x57415645); d.setUint32(12, 0x666d7420);
        d.setUint32(16,16,true); d.setUint16(20,1,true); d.setUint16(22,channels,true);
        d.setUint32(24,rate,true); d.setUint32(28,rate*channels*2,true);
        d.setUint16(32,channels*2,true); d.setUint16(34,16,true);
        d.setUint32(36,0x64617461); d.setUint32(40,2*data.length,true);
        for(let i=0;i<data.length;i++) d.setInt16(44+i*2,data[i],true);
        return b;
    }
"#;

#[test]
fn decode_audio_data_detaches_and_delivers_real_pcm_after_gc() {
    let mut rt = page("https://audio.test/");
    eval(&mut rt, WAVE_HELPER);
    assert_eq!(eval(&mut rt, r#"
        var ac = new AudioContext({sampleRate:48000}), cb, decoded, log=[];
        var pcm=new Int16Array(4800); pcm[0]=16384; pcm[4799]=-32768;
        var src=wave(48000,1,pcm), view=new Uint8Array(src);
        ac.decodeAudioData(src, b=>{cb=b;log.push("callback")}, e=>log.push(e.name))
            .then(b=>{decoded=b;log.push("promise")}, e=>log.push(e.name));
        [src.byteLength,view.length,log.length].join()
    "#), "0,0,0");
    rt.collect_garbage();
    wait_decode(&mut rt, "log.length === 2");
    assert_eq!(eval(&mut rt, r#"
        [log.join(), decoded===cb, decoded instanceof AudioBuffer, decoded.length,
         decoded.sampleRate, decoded.numberOfChannels, decoded.duration,
         decoded.getChannelData(0)[0], decoded.getChannelData(0)[4799]].join()
    "#), "callback,promise,true,true,4800,48000,1,0.1,0.5,-1");
}

#[test]
fn decode_audio_data_resamples_channels_and_uses_the_context_realm() {
    let mut rt = page("https://audio.test/");
    eval(&mut rt, WAVE_HELPER);
    eval(&mut rt, r#"
        var frame=document.createElement("iframe");document.body.appendChild(frame);
        var child=frame.contentWindow, ac=new child.OfflineAudioContext(1,64,48000);
        var up, down, errors=[];
        ac.decodeAudioData(wave(24000,2,[0,-16384,16384,0,-32768,16384]))
            .then(b=>up=b,e=>errors.push(e.name));
        ac.decodeAudioData(wave(96000,1,[0,16384,0,-16384]), null, null)
            .then(b=>down=b,e=>errors.push(e.name));
    "#);
    rt.collect_garbage();
    wait_decode(&mut rt, "errors.length>0 || !!(up && down)");
    assert_eq!(eval(&mut rt, "errors.join()"), "");
    assert_eq!(eval(&mut rt, r#"
        [up instanceof child.AudioBuffer,up.getChannelData(0) instanceof child.Float32Array,
         up.sampleRate,up.length,up.numberOfChannels,up.getChannelData(0).join(),
         up.getChannelData(1).join(),down.getChannelData(0).join()].join("/")
    "#), "true/true/48000/6/2/0,0.25,0.5,-0.25,-1,-1/-0.5,-0.25,0,0.25,0.5,0.5/0.25,-0.25");
}

#[test]
fn decode_audio_data_releases_queue_slots_before_callbacks_and_skips_removed_frames() {
    let mut rt = page("https://audio.test/");
    eval(&mut rt, WAVE_HELPER);
    eval(&mut rt, r#"
        var frame=document.createElement("iframe");document.body.appendChild(frame);
        var child=new frame.contentWindow.AudioContext(), ac=new AudioContext({sampleRate:48000});
        var log=[], next="pending", gone=0, quota="", quotaCallback="";
        function input(){ return wave(48000,1,[16384]); }
        ac.decodeAudioData(input(), first=>{
            log.push(first.getChannelData(0)[0]);
            frame.remove();
            ac.decodeAudioData(input()).then(
                second=>{log.push(second!==first, second.getChannelData(0)[0]);next="done"},
                e=>next=e.name
            );
        });
        for (let i=0;i<31;i++) {
            child.decodeAudioData(input(), ()=>gone++, ()=>gone++);
        }
        ac.decodeAudioData(input(), null, e=>quotaCallback=e.name).catch(e=>quota=e.name);
    "#);
    rt.collect_garbage();
    wait_decode(&mut rt, "next!=='pending' && !!quotaCallback");
    assert_eq!(eval(&mut rt, "[next,log.join(),gone,quota,quotaCallback].join('/')"),
        "done/0.5,true,0.5/0/QuotaExceededError/QuotaExceededError");
}

#[test]
fn decode_audio_data_rejects_bad_data_detached_and_illegal_inputs() {
    let mut rt = page("https://audio.test/");
    assert_eq!(eval(&mut rt, r#"
        var ac = new AudioContext(), src = new Uint8Array([0,1,2,3]).buffer;
        var errors=[], bad, cloned;
        ac.decodeAudioData(src, null, e=>bad=e).catch(e=>errors.push(["bad",e.name,e===bad].join("/")));
        var thrown;
        ac.decodeAudioData(src, null, e=>cloned=e).catch(e=>{thrown=e;errors.push(e.name)});
        ac.decodeAudioData(new Uint8Array(8)).catch(e=>errors.push(e.name));
        var buf=new ArrayBuffer(44);
        ac.decodeAudioData(buf, 12).catch(e=>errors.push(e.name));
        [buf.byteLength,typeof cloned,typeof bad].join()
    "#), "44,undefined,undefined");
    rt.collect_garbage();
    wait_decode(&mut rt, "errors.length===4 && !!cloned");
    assert_eq!(eval(&mut rt, "[errors.sort().join(),cloned===thrown,bad instanceof DOMException].join()"),
        "DataCloneError,TypeError,TypeError,bad/EncodingError/true,true,true");
}

#[test]
fn decode_audio_data_decodes_stereo_flac_and_rejects_bad_frame_crc() {
    let mut rt = page("https://audio.test/");
    // One 48 kHz block with two 16-bit constant subframes, -16384 and +8192.
    assert_eq!(eval(&mut rt, r#"
        var ac=new AudioContext({sampleRate:48000}), answer, failure;
        var source=new Uint8Array([
            102,76,97,67,128,0,0,34,0,16,0,16,0,0,0,0,0,0,11,184,2,240,0,0,0,16,
            0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
            255,248,106,24,0,15,168,0,192,0,0,32,0,200,101
        ]);
        var broken=source.slice();
        broken[broken.length-1]^=1;
        ac.decodeAudioData(source.buffer).then(b=>{
            answer=[b.sampleRate,b.numberOfChannels,b.length,
                b.getChannelData(0).every(v=>v===-0.5),b.getChannelData(1).every(v=>v===0.25)].join();
        },e=>answer=e.name);
        ac.decodeAudioData(broken.buffer).then(()=>failure="decoded",e=>failure=e.name);
        [source.length,broken.length].join()
    "#), "0,0");
    rt.collect_garbage();
    wait_decode(&mut rt, "!!answer && !!failure");
    assert_eq!(eval(&mut rt, "answer"), "48000,2,16,true,true");
    assert_eq!(eval(&mut rt, "failure"), "EncodingError");
}

#[test]
#[ignore = "WPT media-source/webm/test-a-128k-44100Hz-1ch.webm"]
fn decode_audio_data_preserves_vorbis_overlap_and_float_samples() {
    use ferrum_js::{JsVal, value::ObjectKind};
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let data = std::fs::read(base.join("test-a-128k-44100Hz-1ch.webm")).unwrap();
    let mut rt = page("https://audio.test/");
    let id = rt.alloc_obj(None, ObjectKind::ArrayBuffer(data.into()));
    rt.set_global("src", JsVal::Object(id));
    eval(&mut rt, r#"
        var ac = new AudioContext({sampleRate:44100}), answer;
        ac.decodeAudioData(src).then(b=>{
            const pcm = b.getChannelData(0);
            const points = [[0,.0019602],[127,-1.0047282],[128,-.9464088],
                            [44544,.76669592],[89087,.99675083]];
            const matches = points.every(p => Math.abs(pcm[p[0]] - p[1]) < .000002);
            answer = [b.sampleRate,b.numberOfChannels,b.length,matches].join();
        },e=>answer=e.name);
    "#);
    wait_decode(&mut rt, "!!answer");
    assert_eq!(eval(&mut rt, "answer"), "44100,1,89088,true");
}

#[test]
#[ignore = "WPT webcodecs/sfx.flac"]
fn decode_audio_data_preserves_samples_across_wpt_flac_blocks() {
    use ferrum_js::{JsVal, value::ObjectKind};
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let data = std::fs::read(base.join("sfx.flac")).unwrap();
    let mut rt = page("https://audio.test/");
    let id = rt.alloc_obj(None, ObjectKind::ArrayBuffer(data.into()));
    rt.set_global("src", JsVal::Object(id));
    eval(&mut rt, r#"
        var ac=new AudioContext({sampleRate:48000}), answer;
        ac.decodeAudioData(src).then(b=>{
            const pcm=b.getChannelData(0);
            const pos=[0,1,123,4607,4608,5123,9215,9216,10239];
            answer=[b.sampleRate,b.numberOfChannels,b.length,pos.map(i=>pcm[i]*32768).join()].join();
        },e=>answer=e.name);
    "#);
    wait_decode(&mut rt, "!!answer");
    // Reference samples on both sides of each 4608-sample block boundary.
    assert_eq!(eval(&mut rt, "answer"),
        "48000,1,10240,0,2057,32509,13951,15786,32509,26509,27666,20887");
}

#[test]
#[ignore = "Requires WPT movie_5.mp4/movie_5.webm/sound_5.mp3 and Windows audio decoders"]
fn decode_audio_data_uses_real_compressed_tracks() {
    use ferrum_js::{JsVal, value::ObjectKind};
    let base = std::path::PathBuf::from(std::env::var_os("FERRUM_WPT_MEDIA").unwrap());
    let mut rt = page("https://audio.test/");
    eval(&mut rt, "var ac=new AudioContext({sampleRate:48000}), answer");
    for (file, frames) in [("movie_5.mp4", 247432), ("movie_5.webm", 240216), ("sound_5.mp3", 244506)] {
        let data = std::fs::read(base.join(file)).unwrap();
        let id = rt.alloc_obj(None, ObjectKind::ArrayBuffer(data.into()));
        rt.set_global("src", JsVal::Object(id));
        eval(&mut rt, r#"
            answer=null;
            ac.decodeAudioData(src).then(b=>{
                answer=[b.sampleRate,b.length,
                    b.getChannelData(0).some(v=>v!==0)].join();
            },e=>answer=e.name);
        "#);
        wait_decode(&mut rt, "answer!==null");
        assert_eq!(eval(&mut rt, "answer"), format!("48000,{frames},true"), "{file}");
    }
}

#[test]
fn js_fetch_and_xhr_invoke_runtime_net_waker() {
    let (base, peer) = server(2, |_req| {
        thread::sleep(Duration::from_millis(20));
        response(
            "200 OK",
            "Content-Type: application/json\r\n",
            r#"{"ok":true}"#,
        )
    });
    let mut rt = page(&base);
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    rt.set_net_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));

    // 1. Background `fetch()` wakes immediately when headers/body/completion arrive.
    eval(
        &mut rt,
        r#"
        var fetchOut = 'pending';
        fetch('/one').then(r => r.text()).then(t => { fetchOut = t; });
        "#,
    );
    assert!(rt.has_pending_requests());
    let deadline = Instant::now() + Duration::from_secs(5);
    while wakes.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        wakes.load(Ordering::SeqCst) > 0,
        "fetch() background completion must invoke JsRuntime net_waker without polling"
    );
    while rt.has_pending_requests() && Instant::now() < deadline {
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(eval(&mut rt, "fetchOut"), r#"{"ok":true}"#);

    // 2. Background `XMLHttpRequest` also invokes net_waker on completion.
    wakes.store(0, Ordering::SeqCst);
    eval(
        &mut rt,
        r#"
        var xhrOut = 'pending';
        var x = new XMLHttpRequest();
        x.open('GET', '/two', true);
        x.onload = function() { xhrOut = x.responseText; };
        x.send();
        "#,
    );
    assert!(rt.has_pending_requests());
    while wakes.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        wakes.load(Ordering::SeqCst) > 0,
        "XMLHttpRequest background completion must invoke JsRuntime net_waker"
    );
    while rt.has_pending_requests() && Instant::now() < deadline {
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(eval(&mut rt, "xhrOut"), r#"{"ok":true}"#);

    // 3. `blob:` fetch also signals net_waker so queued delivery drains promptly.
    wakes.store(0, Ordering::SeqCst);
    eval(
        &mut rt,
        r#"
        var blobOut = 'pending';
        var bu = URL.createObjectURL(new Blob(['hello-blob'], { type: 'text/plain' }));
        fetch(bu).then(r => r.text()).then(t => { blobOut = t; });
        "#,
    );
    assert!(
        wakes.load(Ordering::SeqCst) > 0,
        "blob: fetch() must invoke net_waker"
    );
    while rt.has_pending_requests() && Instant::now() < deadline {
        rt.tick_timers_and_raf();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(eval(&mut rt, "blobOut"), "hello-blob");

    peer.join().unwrap();
}

#[test]
fn media_capabilities_decoding_info_validation_and_ferrum_media_support() {
    let mut rt = page("https://media.test/");
    eval(
        &mut rt,
        r#"
        var results = {};
        function expectTypeError(key, p) {
            p.then(
                () => { results[key] = 'unexpected-resolve'; },
                e => { results[key] = (e instanceof TypeError) ? 'TypeError' : ('other:' + e); }
            );
        }
        function recordInfo(key, p) {
            p.then(
                info => {
                    results[key] = [
                        info.supported,
                        info.smooth,
                        info.powerEfficient,
                        info.keySystemAccess === null
                    ].join(',');
                },
                e => { results[key] = 'rejected:' + e; }
            );
        }

        // Interface surface & illegal constructor
        var ctorThrows = false;
        try { new MediaCapabilities(); } catch (e) { ctorThrows = e instanceof TypeError; }
        results.iface = [
            navigator.mediaCapabilities instanceof MediaCapabilities,
            Object.prototype.toString.call(navigator.mediaCapabilities),
            MediaCapabilities.prototype.decodingInfo.length,
            ctorThrows
        ].join(',');

        // Invalid invocations & configs must reject with TypeError (not throw synchronously)
        expectTypeError('brand', MediaCapabilities.prototype.decodingInfo.call({}, {
            type: 'file', audio: { contentType: 'audio/wav' }
        }));
        expectTypeError('missingArg', navigator.mediaCapabilities.decodingInfo());
        expectTypeError('nullArg', navigator.mediaCapabilities.decodingInfo(null));
        expectTypeError('primArg', navigator.mediaCapabilities.decodingInfo('file'));
        expectTypeError('missingType', navigator.mediaCapabilities.decodingInfo({
            audio: { contentType: 'audio/wav' }
        }));
        expectTypeError('badType', navigator.mediaCapabilities.decodingInfo({
            type: 'webrtc', audio: { contentType: 'audio/wav' }
        }));
        expectTypeError('noStreams', navigator.mediaCapabilities.decodingInfo({ type: 'file' }));
        expectTypeError('badVideoMime', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'audio/webm; codecs="opus"', width: 640, height: 360, bitrate: 500000, framerate: 30 }
        }));
        expectTypeError('multiCodecVideo', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"', width: 640, height: 360, bitrate: 500000, framerate: 30 }
        }));
        expectTypeError('zeroWidth', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/mp4; codecs="avc1.42E01E"', width: 0, height: 360, bitrate: 500000, framerate: 30 }
        }));
        expectTypeError('negHeight', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/mp4; codecs="avc1.42E01E"', width: 640, height: -1, bitrate: 500000, framerate: 30 }
        }));
        expectTypeError('nanBitrate', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/mp4; codecs="avc1.42E01E"', width: 640, height: 360, bitrate: NaN, framerate: 30 }
        }));
        expectTypeError('zeroFps', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/mp4; codecs="avc1.42E01E"', width: 640, height: 360, bitrate: 500000, framerate: 0 }
        }));
        expectTypeError('infFps', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/mp4; codecs="avc1.42E01E"', width: 640, height: 360, bitrate: 500000, framerate: Infinity }
        }));
        expectTypeError('badAudioMime', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'video/webm; codecs="vp9"' }
        }));
        expectTypeError('symbolChannels', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'audio/wav', channels: Symbol('ch') }
        }));
        recordInfo('unsupportedChannelsZero', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'audio/wav', channels: '0' }
        }));
        recordInfo('unsupportedChannelsStereo', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'audio/wav', channels: 'stereo' }
        }));
        expectTypeError('badSampleRate', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'audio/wav', samplerate: 0 }
        }));
        recordInfo('ksOnFile', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'audio/wav' },
            keySystemConfiguration: { keySystem: 'com.widevine.alpha' }
        }));
        expectTypeError('ksEmpty', navigator.mediaCapabilities.decodingInfo({
            type: 'media-source',
            audio: { contentType: 'audio/webm; codecs="opus"' },
            keySystemConfiguration: { keySystem: '' }
        }));

        // Supported / unsupported resolution consistent with ferrum_media
        recordInfo('wavFile', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'audio/wav', channels: '2', bitrate: 1411200, samplerate: 44100 }
        }));
        recordInfo('wavMse', navigator.mediaCapabilities.decodingInfo({
            type: 'media-source',
            audio: { contentType: 'audio/wav' }
        }));
        for (const [name, channels, samplerate] of [
            ['flacStereo', '2', 48000], ['flacMono', '1.0', 8000],
            ['flacSurround', '5.1', 48000], ['flacLow', '1', 7349], ['flacHigh', '2', 192001]
        ]) {
            recordInfo(name, navigator.mediaCapabilities.decodingInfo({
                type: 'file', audio: { contentType: 'audio/flac', channels, samplerate }
            }));
        }
        for (const [name, contentType, channels, samplerate] of [
            ['oggStereo', 'audio/ogg', '2', 44100],
            ['oggMono', 'audio/ogg; codecs=vorbis', '1.0', 48000],
            ['oggSurround', 'audio/ogg', '6', 48000],
            ['oggLow', 'audio/ogg', '2', 7349],
            ['oggOpusSurround', 'audio/ogg; codecs=opus', '5.1', 48000],
            ['oggVorbisSurround', 'audio/ogg; codecs=vorbis', '6', 48000],
            ['webmSurround', 'audio/webm', '6', 48000],
        ]) {
            recordInfo(name, navigator.mediaCapabilities.decodingInfo({
                type: 'file', audio: { contentType, channels, samplerate }
            }));
        }
        recordInfo('hevcUnsupported', navigator.mediaCapabilities.decodingInfo({
            type: 'media-source',
            video: { contentType: 'video/mp4; codecs="hev1.2.4.L93.B0"', width: 1920, height: 1080, bitrate: 4000000, framerate: 30 }
        }));
        recordInfo('theoraUnsupported', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'video/ogg; codecs="theora"', width: 640, height: 360, bitrate: 800000, framerate: 24 }
        }));
        recordInfo('appOggAudio', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'application/ogg; codecs="vorbis"' }
        }));
        recordInfo('appMp4Video', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'application/mp4; codecs="avc1.42E01E"', width: 640, height: 360, bitrate: 800000, framerate: 24 }
        }));
        expectTypeError('appMultiCodec', navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            video: { contentType: 'application/ogg; codecs="theora, vorbis"', width: 640, height: 360, bitrate: 800000, framerate: 24 }
        }));
        recordInfo('drmUnsupported', navigator.mediaCapabilities.decodingInfo({
            type: 'media-source',
            video: { contentType: 'video/webm; codecs="vp09.00.10.08"', width: 1280, height: 720, bitrate: 2000000, framerate: 30 },
            keySystemConfiguration: { keySystem: 'com.widevine.alpha', video: { robustness: 'SW_SECURE_CRYPTO' } }
        }));
        recordInfo('hdrUnsupported', navigator.mediaCapabilities.decodingInfo({
            type: 'media-source',
            video: { contentType: 'video/webm; codecs="vp09.00.10.08"', width: 1280, height: 720, bitrate: 2000000, framerate: 30, transferFunction: 'pq' }
        }));

        // Cross-check parity with MediaSource.isTypeSupported and video.canPlayType
        var vEl = document.getElementById('v');
        var probes = [
            ['video/webm; codecs="vp8"', true],
            ['video/mp4; codecs="hev1.1.6.L93.B0"', true],
            ['video/mp4; codecs="hvc1.1.6.L60.90"', true],
            ['video/webm; codecs="vp09.00.10.08"', true],
            ['video/mp4; codecs="av01.0.05M.08"', true],
            ['video/mp4; codecs="avc1.42E01E"', true],
            ['audio/webm; codecs="opus"', false],
            ['audio/mp4; codecs="ac-3"', false],
            ['audio/flac', false],
            ['audio/webm; codecs="vorbis"', false],
            ['audio/ogg; codecs="vorbis"', false],
            ['audio/ogg; codecs="opus"', false],
            ['audio/mp4; codecs="mp4a.40.2"', false]
        ];
        Promise.all(probes.map(function(entry) {
            var ct = entry[0], isVid = entry[1];
            var mseCfg = isVid
                ? { type: 'media-source', video: { contentType: ct, width: 1280, height: 720, bitrate: 1500000, framerate: 29.97 } }
                : { type: 'media-source', audio: { contentType: ct, channels: '2', bitrate: 128000, samplerate: 48000 } };
            var fileCfg = isVid
                ? { type: 'file', video: { contentType: ct, width: 1280, height: 720, bitrate: 1500000, framerate: 29.97 } }
                : { type: 'file', audio: { contentType: ct, channels: '2', bitrate: 128000, samplerate: 48000 } };
            return Promise.all([
                navigator.mediaCapabilities.decodingInfo(mseCfg),
                navigator.mediaCapabilities.decodingInfo(fileCfg)
            ]).then(function(pair) {
                var mseMatch = pair[0].supported === MediaSource.isTypeSupported(ct)
                    && pair[0].smooth === pair[0].supported
                    && pair[0].powerEfficient === pair[0].supported;
                var fileMatch = pair[1].supported === (vEl.canPlayType(ct) !== '')
                    && pair[1].smooth === pair[1].supported
                    && pair[1].powerEfficient === pair[1].supported;
                return mseMatch && fileMatch;
            });
        })).then(function(flags) {
            results.parity = flags.every(Boolean);
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "results.iface"),
        "true|[object MediaCapabilities]|1|true".replace('|', ",")
    );
    for key in [
        "brand",
        "missingArg",
        "nullArg",
        "primArg",
        "missingType",
        "badType",
        "noStreams",
        "badVideoMime",
        "multiCodecVideo",
        "zeroWidth",
        "negHeight",
        "nanBitrate",
        "zeroFps",
        "infFps",
        "badAudioMime",
        "symbolChannels",
        "badSampleRate",
        "ksEmpty",
        "appMultiCodec",
    ] {
        assert_eq!(
            eval(&mut rt, &format!("results.{key}")),
            "TypeError",
            "expected TypeError for {key}"
        );
    }
    assert_eq!(
        eval(&mut rt, "results.unsupportedChannelsZero"),
        "false,false,false,true"
    );
    assert_eq!(
        eval(&mut rt, "results.unsupportedChannelsStereo"),
        "false,false,false,true"
    );
    assert_eq!(eval(&mut rt, "results.ksOnFile"), "false,false,false,true");
    assert_eq!(eval(&mut rt, "results.wavFile"), "true,true,true,true");
    assert_eq!(eval(&mut rt, "results.wavMse"), "false,false,false,true");
    for key in ["flacStereo", "flacMono", "oggStereo", "oggMono"] {
        assert_eq!(eval(&mut rt, &format!("results.{key}")), "true,true,true,true");
    }
    for key in [
        "flacSurround", "flacLow", "flacHigh", "oggSurround", "oggLow",
        "oggOpusSurround", "oggVorbisSurround", "webmSurround",
    ] {
        assert_eq!(eval(&mut rt, &format!("results.{key}")), "false,false,false,true");
    }
    assert_eq!(
        eval(&mut rt, "results.hevcUnsupported"),
        "false,false,false,true"
    );
    assert_eq!(
        eval(&mut rt, "results.theoraUnsupported"),
        "false,false,false,true"
    );
    assert_eq!(
        eval(&mut rt, "results.appOggAudio"),
        "false,false,false,true"
    );
    assert_eq!(
        eval(&mut rt, "results.appMp4Video"),
        "false,false,false,true"
    );
    assert_eq!(
        eval(&mut rt, "results.drmUnsupported"),
        "false,false,false,true"
    );
    assert_eq!(
        eval(&mut rt, "results.hdrUnsupported"),
        "false,false,false,true"
    );
    assert_eq!(eval(&mut rt, "results.parity"), "true");
}

#[test]
fn offline_audio_context_and_float32_audio_buffer_lifecycle() {
    let mut rt = page("https://audio.test/");
    eval(
        &mut rt,
        r#"
        var log = {};

        // 1. Inheritance and separation from AudioContext
        var ac = new AudioContext();
        var off1 = new OfflineAudioContext(2, 512, 48000);
        var off2 = new OfflineAudioContext({ length: 64, sampleRate: 44100 });
        var baseThrows = false;
        try { new BaseAudioContext(); } catch (e) { baseThrows = e instanceof TypeError; }
        var noNewThrows = false;
        try { OfflineAudioContext(1, 64, 44100); } catch (e) { noNewThrows = e instanceof TypeError; }

        log.hierarchy = [
            OfflineAudioContext !== AudioContext,
            off1 instanceof OfflineAudioContext,
            off1 instanceof BaseAudioContext,
            off1 instanceof EventTarget,
            !(off1 instanceof AudioContext),
            ac instanceof AudioContext,
            ac instanceof BaseAudioContext,
            ac instanceof EventTarget,
            !(ac instanceof OfflineAudioContext),
            baseThrows,
            noNewThrows,
            off1.length,
            off1.sampleRate,
            off1.state,
            off1.oncomplete === null,
            off1.destination.maxChannelCount,
            off2.length,
            off2.sampleRate,
            off2.destination.maxChannelCount
        ].join('|');

        // 2. Bounds validation
        function errName(fn) {
            try { fn(); return 'none'; } catch (e) { return e.name; }
        }
        log.validation = [
            errName(() => new OfflineAudioContext()),
            errName(() => new OfflineAudioContext(1, 64)),
            errName(() => new OfflineAudioContext({})),
            errName(() => new OfflineAudioContext(0, 64, 44100)),
            errName(() => new OfflineAudioContext(33, 64, 44100)),
            errName(() => new OfflineAudioContext(-1, 64, 44100)),
            errName(() => new OfflineAudioContext(1, 0, 44100)),
            errName(() => new OfflineAudioContext(1, 64, 1000)),
            errName(() => new OfflineAudioContext(1, 64, NaN)),
            errName(() => new OfflineAudioContext(1, 100000000, 44100))
        ].join('|');

        // 3. Real-world Web Audio probe graph (oscillator + dynamics compressor) + startRendering()
        var osc = off1.createOscillator();
        osc.type = 'triangle';
        var chained = osc.frequency.setValueAtTime(10000, off1.currentTime) === osc.frequency;
        var comp = off1.createDynamicsCompressor();
        comp.threshold.setValueAtTime(-50, off1.currentTime);
        comp.knee.setValueAtTime(40, off1.currentTime);
        comp.ratio.setValueAtTime(12, off1.currentTime);
        comp.attack.setValueAtTime(0, off1.currentTime);
        comp.release.setValueAtTime(0.25, off1.currentTime);
        osc.connect(comp);
        comp.connect(off1.destination);
        osc.start(0);

        var completeEvents = [];
        var resolvedBuf = null;
        var secondReject = 'pending';

        var p1 = off1.startRendering();
        log.stateWhileRunning = off1.state;
        // Listeners attached in the same turn after startRendering() must still fire.
        off1.oncomplete = function(e) {
            completeEvents.push(['oncomplete', e instanceof OfflineAudioCompletionEvent, e instanceof Event, e.type, e.isTrusted, e.target === off1, e.renderedBuffer].join(':'));
            log.oncompleteBuf = e.renderedBuffer;
        };
        off1.addEventListener('complete', function(e) {
            completeEvents.push(['listener', e.type, e.renderedBuffer instanceof AudioBuffer].join(':'));
        });
        p1.then(function(buf) {
            resolvedBuf = buf;
            var ch0Data = buf.getChannelData(0);
            var ch1Data = buf.getChannelData(1);
            var maxAbs0 = 0, maxAbs1 = 0, allFinite = true;
            for (var i = 0; i < ch0Data.length; i++) {
                if (!Number.isFinite(ch0Data[i]) || !Number.isFinite(ch1Data[i])) allFinite = false;
                if (Math.abs(ch0Data[i]) > maxAbs0) maxAbs0 = Math.abs(ch0Data[i]);
                if (Math.abs(ch1Data[i]) > maxAbs1) maxAbs1 = Math.abs(ch1Data[i]);
            }
            log.afterRender = [
                buf instanceof AudioBuffer,
                log.oncompleteBuf === undefined,
                buf.numberOfChannels,
                buf.length,
                buf.sampleRate,
                off1.state,
                chained,
                ch0Data instanceof Float32Array,
                ch0Data.length,
                ch0Data === buf.getChannelData(0),
                ch0Data !== ch1Data,
                completeEvents.length,
                allFinite,
                maxAbs0 > 0.01 && maxAbs0 < 0.5,
                maxAbs1 > 0.01 && maxAbs1 < 0.5,
                comp.reduction < -20
            ].join('|');
        });
        off1.startRendering().then(
            () => { secondReject = 'resolved'; },
            e => { secondReject = [e instanceof DOMException, e.name, e.code].join(','); }
        );

        // 4. AudioBuffer Float32Array channel identity, bounds, copyFromChannel/copyToChannel
        var buf = ac.createBuffer(2, 8, 44100);
        var ch0 = buf.getChannelData(0);
        var ch1 = buf.getChannelData(1);
        ch0[0] = 0.25;
        ch0[1] = -0.5;
        ch0[2] = 0.75;
        ch0[3] = 1.0;

        var dst = new Float32Array(4);
        buf.copyFromChannel(dst, 0, 1);
        var src = new Float32Array([0.125, 0.375, 0.625]);
        buf.copyToChannel(src, 1, 2);
        // Self-aliasing copy must not panic or corrupt overlapping elements
        buf.copyToChannel(ch0.subarray(0, 3), 0, 1);
        // Non-zero byteOffset view
        var ab = new ArrayBuffer(24);
        var subDst = new Float32Array(ab, 8, 3);
        buf.copyFromChannel(subDst, 1, 2);

        log.buffer = [
            ch0 instanceof Float32Array,
            buf.getChannelData(0) === ch0,
            buf.getChannelData(0)[0],
            buf.getChannelData(0)[1],
            buf.getChannelData(0)[2],
            buf.getChannelData(0)[3],
            dst[0], dst[1], dst[2], dst[3],
            ch1[2], ch1[3], ch1[4],
            subDst[0], subDst[1], subDst[2],
            errName(() => buf.getChannelData(2)),
            errName(() => buf.getChannelData(-1)),
            errName(() => buf.copyFromChannel(dst, 2)),
            errName(() => buf.copyToChannel(new Int32Array(4), 0))
        ].join('|');
        globalThis._keepBuf = buf;
        globalThis._keepCh0 = ch0;
        "#,
    );
    rt.drain_microtasks();
    // Verify GC retains AudioBuffer channel Float32Arrays and queued `complete` task across GC.
    rt.collect_garbage();
    rt.tick_timers_and_raf();

    assert_eq!(
        eval(&mut rt, "log.hierarchy"),
        "true|true|true|true|true|true|true|true|true|true|true|512|48000|suspended|true|2|64|44100|1"
    );
    assert_eq!(
        eval(&mut rt, "log.validation"),
        "TypeError|TypeError|TypeError|NotSupportedError|NotSupportedError|NotSupportedError|NotSupportedError|NotSupportedError|TypeError|RangeError"
    );
    assert_eq!(eval(&mut rt, "log.stateWhileRunning"), "running");
    assert_eq!(
        eval(&mut rt, "log.afterRender"),
        "true|true|2|512|48000|closed|true|true|512|true|true|0|true|true|true|true"
    );
    assert_eq!(
        eval(
            &mut rt,
            "[completeEvents.length, resolvedBuf === log.oncompleteBuf].join('|')"
        ),
        "2|true"
    );
    assert_eq!(eval(&mut rt, "secondReject"), "true,InvalidStateError,11");
    assert_eq!(
        eval(&mut rt, "log.buffer"),
        "true|true|0.25|0.25|-0.5|0.75|-0.5|0.75|1|0|0.125|0.375|0.625|0.125|0.375|0.625|IndexSizeError|IndexSizeError|IndexSizeError|TypeError"
    );
    // Verify GC retains AudioBuffer channel Float32Arrays without losing identity or data.
    assert_eq!(
        eval(
            &mut rt,
            "_keepBuf.getChannelData(0) === _keepCh0 && _keepBuf.getChannelData(0)[0] === 0.25"
        ),
        "true"
    );
}

#[test]
fn offline_audio_graph_dsp_renders_buffers_gain_ramps_filters_and_rejects_unsupported_nodes() {
    let mut rt = page("https://audio-dsp.test/");
    eval(
        &mut rt,
        r#"
        var dsp = {};
        function errName(fn) {
            try { fn(); return 'none'; } catch (e) { return e.name; }
        }

        // 1. Populated AudioBufferSourceNode -> GainNode -> destination renders exact scaled samples.
        var ctx1 = new OfflineAudioContext(2, 4, 44100);
        var srcBuf = ctx1.createBuffer(2, 4, 44100);
        srcBuf.getChannelData(0).set([0.5, -0.25, 0.75, 1.0]);
        srcBuf.getChannelData(1).set([-0.5, 0.25, -0.75, -1.0]);
        var src = ctx1.createBufferSource();
        src.buffer = srcBuf;
        var gain = ctx1.createGain();
        gain.gain.value = 0.5;
        src.connect(gain).connect(ctx1.destination);
        src.start(0);
        ctx1.startRendering().then(function(out) {
            var c0 = Array.from(out.getChannelData(0));
            var c1 = Array.from(out.getChannelData(1));
            dsp.bufGain = c0.join(',') + '|' + c1.join(',');
        });

        // 2. OscillatorNode + AudioParam linearRamp + BiquadFilterNode renders real filtered ramp.
        var ctx2 = new OfflineAudioContext(1, 128, 44100);
        var osc = ctx2.createOscillator();
        osc.type = 'sawtooth';
        osc.frequency.setValueAtTime(1000, 0);
        var env = ctx2.createGain();
        env.gain.setValueAtTime(0.0, 0.0);
        env.gain.linearRampToValueAtTime(1.0, 128 / 44100);
        var lpf = ctx2.createBiquadFilter();
        lpf.type = 'lowpass';
        lpf.frequency.value = 2000;
        osc.connect(env).connect(lpf).connect(ctx2.destination);
        osc.start(0);
        dsp.doubleStart = errName(() => osc.start(0));
        dsp.crossCtx = errName(() => osc.connect(ctx1.destination));
        ctx2.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var earlyMax = 0, lateMax = 0;
            for (var i = 0; i < 16; i++) earlyMax = Math.max(earlyMax, Math.abs(d[i]));
            for (var i = 64; i < 128; i++) lateMax = Math.max(lateMax, Math.abs(d[i]));
            dsp.rampFilter = [Math.abs(d[0]) < 1e-6, lateMax > earlyMax && lateMax > 0.1].join('|');
        });

        // 3. Disconnecting a source stops it from contributing to destination.
        var ctx3 = new OfflineAudioContext(1, 32, 44100);
        var osc3 = ctx3.createOscillator();
        osc3.connect(ctx3.destination);
        osc3.start(0);
        osc3.disconnect(ctx3.destination);
        ctx3.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var sum = 0;
            for (var i = 0; i < d.length; i++) sum += Math.abs(d[i]);
            dsp.disconnectedSilence = (sum === 0);
        });

        // 4. Unsupported live node connected into offline graph rejects with NotSupportedError.
        var ctx4 = new OfflineAudioContext(1, 32, 44100);
        var sp = ctx4.createScriptProcessor();
        sp.connect(ctx4.destination);
        var ctx4CompleteFired = false;
        ctx4.oncomplete = function() { ctx4CompleteFired = true; };
        ctx4.startRendering().then(
            () => { dsp.unsupportedNode = 'resolved'; },
            e => { dsp.unsupportedNode = [e instanceof DOMException, e.name, e.code, ctx4CompleteFired].join(','); }
        );

        // 5. Connected node stays GC-reachable through destination even if JS drops local ref.
        globalThis._gcCtx = new OfflineAudioContext(1, 64, 44100);
        (function() {
            var o = _gcCtx.createOscillator();
            o.frequency.value = 440;
            o.connect(_gcCtx.destination);
            o.start(0);
        })();
        "#,
    );
    // Force GC before starting render on `_gcCtx` to verify graph edges retain upstream nodes.
    rt.collect_garbage();
    eval(
        &mut rt,
        r#"
        _gcCtx.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var peak = 0;
            for (var i = 0; i < d.length; i++) peak = Math.max(peak, Math.abs(d[i]));
            dsp.gcGraphAlive = peak > 0.5;
        });
        "#,
    );
    rt.drain_microtasks();

    assert_eq!(
        eval(&mut rt, "dsp.bufGain"),
        "0.25,-0.125,0.375,0.5|-0.25,0.125,-0.375,-0.5"
    );
    assert_eq!(eval(&mut rt, "dsp.doubleStart"), "InvalidStateError");
    assert_eq!(eval(&mut rt, "dsp.crossCtx"), "InvalidAccessError");
    assert_eq!(eval(&mut rt, "dsp.rampFilter"), "true|true");
    assert_eq!(eval(&mut rt, "dsp.disconnectedSilence"), "true");
    assert_eq!(
        eval(&mut rt, "dsp.unsupportedNode"),
        "true,NotSupportedError,9,false"
    );
    assert_eq!(eval(&mut rt, "dsp.gcGraphAlive"), "true");
}

#[test]
fn offline_audio_dsp_cycles_cancel_and_hold_content_duration_speaker_downmix_and_memory_budget() {
    let mut rt = page("https://audio-dsp-edge.test/");
    eval(
        &mut rt,
        r#"
        var edge = {};

        // 1. Cyclic branch feeding destination must NOT silence an independent source feeding destination.
        var c1 = new OfflineAudioContext(1, 4, 44100);
        var b1 = c1.createBuffer(1, 4, 44100);
        b1.getChannelData(0).set([0.25, 0.5, 0.75, 1.0]);
        var s1 = c1.createBufferSource();
        s1.buffer = b1;
        s1.connect(c1.destination);
        s1.start(0);
        var selfLoop = c1.createGain();
        selfLoop.connect(selfLoop);
        selfLoop.connect(c1.destination);
        c1.startRendering().then(function(out) {
            edge.cycleIndependent = Array.from(out.getChannelData(0)).join(',');
        });

        // 2. cancelAndHoldAtTime inside linear & exponential ramps preserves the pre-cancel ramp segment.
        var c2 = new OfflineAudioContext(1, 4000, 4000);
        var ones = c2.createBuffer(1, 4000, 4000);
        ones.getChannelData(0).fill(1.0);
        var s2 = c2.createBufferSource();
        s2.buffer = ones;
        var gLin = c2.createGain();
        gLin.gain.setValueAtTime(0.0, 0.0);
        gLin.gain.linearRampToValueAtTime(1.0, 1.0);
        gLin.gain.cancelAndHoldAtTime(0.5);
        s2.connect(gLin).connect(c2.destination);
        s2.start(0);
        c2.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            edge.linHold = [
                Math.abs(d[0] - 0.0) < 1e-4,
                Math.abs(d[1000] - 0.25) < 1e-3,
                Math.abs(d[2000] - 0.5) < 1e-3,
                Math.abs(d[3000] - 0.5) < 1e-3
            ].join(',');
        });

        var c2e = new OfflineAudioContext(1, 4000, 4000);
        var onesE = c2e.createBuffer(1, 4000, 4000);
        onesE.getChannelData(0).fill(1.0);
        var s2e = c2e.createBufferSource();
        s2e.buffer = onesE;
        var gExp = c2e.createGain();
        gExp.gain.setValueAtTime(1.0, 0.0);
        gExp.gain.exponentialRampToValueAtTime(16.0, 1.0);
        gExp.gain.cancelAndHoldAtTime(0.5);
        s2e.connect(gExp).connect(c2e.destination);
        s2e.start(0);
        c2e.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            edge.expHold = [
                Math.abs(d[0] - 1.0) < 1e-3,
                Math.abs(d[1000] - 2.0) < 1e-2,
                Math.abs(d[2000] - 4.0) < 1e-2,
                Math.abs(d[3000] - 4.0) < 1e-2
            ].join(',');
        });

        // 3. AudioBufferSourceNode.start(when, offset, duration) measures buffer content, not output time.
        var c3 = new OfflineAudioContext(1, 9000, 3000);
        var b3 = c3.createBuffer(1, 9000, 3000);
        b3.getChannelData(0).fill(1.0);
        var s3 = c3.createBufferSource();
        s3.buffer = b3;
        s3.playbackRate.value = 0.5;
        s3.connect(c3.destination);
        s3.start(0, 0, 1); // 1s of buffer content at 0.5x rate => 2s = 6000 nonzero samples at 3000 Hz
        c3.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var nonzero = 0;
            for (var i = 0; i < d.length; i++) {
                if (d[i] !== 0) nonzero++;
            }
            edge.contentDuration = nonzero + '|' + d[5999] + '|' + d[6000];
        });

        // 4. 5.1 -> stereo speaker downmix: center maps to [SQRT(0.5), SQRT(0.5)], LFE is excluded.
        var c4 = new OfflineAudioContext(2, 4, 44100);
        var b51Center = c4.createBuffer(6, 4, 44100);
        b51Center.getChannelData(2).fill(1.0); // Center channel only
        var sCenter = c4.createBufferSource();
        sCenter.buffer = b51Center;
        sCenter.connect(c4.destination);
        sCenter.start(0);
        c4.startRendering().then(function(out) {
            var l = out.getChannelData(0)[0];
            var r = out.getChannelData(1)[0];
            var sq = Math.SQRT1_2;
            edge.centerDownmix = (Math.abs(l - sq) < 1e-5) + ',' + (Math.abs(r - sq) < 1e-5);
        });

        var c4lfe = new OfflineAudioContext(2, 4, 44100);
        var b51Lfe = c4lfe.createBuffer(6, 4, 44100);
        b51Lfe.getChannelData(3).fill(1.0); // LFE channel only
        var sLfe = c4lfe.createBufferSource();
        sLfe.buffer = b51Lfe;
        sLfe.connect(c4lfe.destination);
        sLfe.start(0);
        c4lfe.startRendering().then(function(out) {
            edge.lfeExcluded = (out.getChannelData(0)[0] === 0 && out.getChannelData(1)[0] === 0);
        });

        // 5. Shared AudioBuffer snapshot across many sources stays within budget, while oversized
        //    multi-channel intermediate graphs reject cleanly with RangeError before allocation.
        var c5 = new OfflineAudioContext(1, 16, 44100);
        var sharedBuf = c5.createBuffer(1, 16, 44100);
        sharedBuf.getChannelData(0).fill(0.1);
        for (var k = 0; k < 10; k++) {
            var sk = c5.createBufferSource();
            sk.buffer = sharedBuf;
            sk.connect(c5.destination);
            sk.start(0);
        }
        c5.startRendering().then(function(out) {
            edge.sharedSum = Math.abs(out.getChannelData(0)[0] - 1.0) < 1e-4;
        });

        // 32-channel source buffer (1 sample) feeding a 2,100,000-sample mono context =>
        // intermediate 32-channel node buffer alone is 32 * 2,100,000 * 4 = 268.8 MB > 256 MiB.
        var c5big = new OfflineAudioContext(1, 2100000, 44100);
        var b32 = c5big.createBuffer(32, 1, 44100);
        var s32 = c5big.createBufferSource();
        s32.buffer = b32;
        var g32 = c5big.createGain();
        s32.connect(g32).connect(c5big.destination);
        s32.start(0);
        c5big.startRendering().then(
            () => { edge.budgetReject = 'resolved'; },
            e => { edge.budgetReject = e.name; }
        );
        "#,
    );
    rt.drain_microtasks();

    assert_eq!(eval(&mut rt, "edge.cycleIndependent"), "0.25,0.5,0.75,1");
    assert_eq!(eval(&mut rt, "edge.linHold"), "true,true,true,true");
    assert_eq!(eval(&mut rt, "edge.expHold"), "true,true,true,true");
    assert_eq!(eval(&mut rt, "edge.contentDuration"), "6000|1|0");
    assert_eq!(eval(&mut rt, "edge.centerDownmix"), "true,true");
    assert_eq!(eval(&mut rt, "edge.lfeExcluded"), "true");
    assert_eq!(eval(&mut rt, "edge.sharedSum"), "true");
    assert_eq!(eval(&mut rt, "edge.budgetReject"), "RangeError");
}

#[test]
fn navigator_uadata_high_entropy_values_and_media_session_api() {
    let mut rt = page("https://media.test/watch/123");
    eval(
        &mut rt,
        r#"
        var ua = {};
        function expectReject(key, p) {
            p.then(
                () => { ua[key] = 'resolved'; },
                e => { ua[key] = (e instanceof TypeError) ? 'TypeError' : String(e); }
            );
        }

        // UA-CH getHighEntropyValues validation
        expectReject('missing', navigator.userAgentData.getHighEntropyValues());
        expectReject('nullHint', navigator.userAgentData.getHighEntropyValues(null));
        expectReject('stringHint', navigator.userAgentData.getHighEntropyValues('architecture'));
        expectReject('numHint', navigator.userAgentData.getHighEntropyValues(123));
        expectReject('plainObj', navigator.userAgentData.getHighEntropyValues({}));
        expectReject('symElem', navigator.userAgentData.getHighEntropyValues([Symbol('x')]));
        expectReject('badThis', NavigatorUAData.prototype.getHighEntropyValues.call({}, []));

        navigator.userAgentData.getHighEntropyValues([]).then(v => {
            ua.emptyKeys = Object.keys(v).sort().join(',');
        });
        navigator.userAgentData.getHighEntropyValues(['architecture', 'platformVersion', 'unknownHint']).then(v => {
            ua.subset = [
                Object.keys(v).sort().join(','),
                v.architecture,
                v.platformVersion,
                v.platform,
                v.mobile,
                'bitness' in v,
                'fullVersionList' in v,
                'unknownHint' in v
            ].join('|');
        });
        navigator.userAgentData.getHighEntropyValues(new Set([
            'architecture', 'bitness', 'formFactors', 'fullVersionList',
            'model', 'platformVersion', 'uaFullVersion', 'wow64'
        ])).then(v => {
            ua.all = [
                Object.keys(v).sort().join(','),
                v.architecture,
                v.bitness,
                v.formFactors.join(','),
                v.fullVersionList.length,
                v.model === '',
                v.platformVersion,
                v.uaFullVersion.length > 0,
                v.wow64
            ].join('|');
        });

        // W3C Media Session & MediaMetadata
        var ms = navigator.mediaSession;
        function errName(fn) {
            try { fn(); return 'none'; } catch (e) { return e.name; }
        }
        var emptyMeta = new MediaMetadata();
        var meta = new MediaMetadata({
            title: 'Demo Track',
            artist: 'Ferrum Artist',
            album: 'Test Album',
            artwork: [
                { src: '/poster.png', sizes: '512x512', type: 'image/png' }
            ]
        });
        ms.metadata = meta;
        ms.playbackState = 'playing';
        var stateAfterPlaying = ms.playbackState;
        ms.playbackState = 'not-a-valid-state'; // ignored per WebIDL enum setter
        var stateAfterInvalid = ms.playbackState;
        ms.playbackState = 'paused';
        var stateAfterPaused = ms.playbackState;

        var handlerFn = function() {};
        ms.setActionHandler('play', handlerFn);
        ms.setActionHandler('pause', handlerFn);
        ms.setActionHandler('seekto', null);
        ms.setPositionState({ duration: 120, playbackRate: 1.5, position: 30 });
        ms.setPositionState({ duration: Infinity, playbackRate: 1, position: 10 });
        ms.setPositionState({});
        ms.setPositionState(null);
        ms.setPositionState();

        globalThis._msOut = [
            ms instanceof MediaSession,
            meta instanceof MediaMetadata,
            emptyMeta.title === '' && emptyMeta.artist === '' && emptyMeta.album === '' && emptyMeta.artwork.length === 0,
            meta.title,
            meta.artist,
            meta.album,
            meta.artwork.length,
            meta.artwork[0].src,
            meta.artwork[0].sizes,
            meta.artwork[0].type,
            Object.isFrozen(meta.artwork),
            ms.metadata === meta,
            stateAfterPlaying,
            stateAfterInvalid,
            stateAfterPaused,
            errName(() => new MediaSession()),
            errName(() => MediaMetadata()),
            errName(() => new MediaMetadata({ artwork: [{ sizes: '96x96' }] })),
            errName(() => new MediaMetadata({ artwork: 'bad' })),
            errName(() => { ms.metadata = {}; }),
            errName(() => { ms.playbackState = Symbol('s'); }),
            errName(() => ms.setActionHandler('bogus', handlerFn)),
            errName(() => ms.setActionHandler('play', 123)),
            errName(() => ms.setActionHandler('play')),
            errName(() => ms.setPositionState({ position: 5 })),
            errName(() => ms.setPositionState({ duration: -1 })),
            errName(() => ms.setPositionState({ duration: NaN })),
            errName(() => ms.setPositionState({ duration: 60, playbackRate: 0 })),
            errName(() => ms.setPositionState({ duration: 60, playbackRate: Infinity })),
            errName(() => ms.setPositionState({ duration: 60, position: -1 })),
            errName(() => ms.setPositionState({ duration: 60, position: 61 }))
        ].join('|');
        "#,
    );
    rt.drain_microtasks();
    rt.collect_garbage();

    for key in [
        "missing",
        "nullHint",
        "stringHint",
        "numHint",
        "plainObj",
        "symElem",
        "badThis",
    ] {
        assert_eq!(eval(&mut rt, &format!("ua.{key}")), "TypeError", "{key}");
    }
    assert_eq!(eval(&mut rt, "ua.emptyKeys"), "brands,mobile,platform");
    assert_eq!(
        eval(&mut rt, "ua.subset"),
        "architecture,brands,mobile,platform,platformVersion|x86|19.0.0|Windows|false|false|false|false"
    );
    assert_eq!(
        eval(&mut rt, "ua.all"),
        "architecture,bitness,brands,formFactors,fullVersionList,mobile,model,platform,platformVersion,uaFullVersion,wow64|x86|64|Desktop|2|true|19.0.0|true|false"
    );
    assert_eq!(
        eval(&mut rt, "_msOut"),
        "true|true|true|Demo Track|Ferrum Artist|Test Album|1|https://media.test/poster.png|512x512|image/png|true|true|playing|playing|paused|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError"
    );
    // Verify MediaSession metadata survives GC cleanly.
    assert_eq!(
        eval(&mut rt, "navigator.mediaSession.metadata.artwork[0].src"),
        "https://media.test/poster.png"
    );
}

#[test]
fn offline_audio_dsp_reverse_loop_disconnect_numeric_fractional_times_ended_and_bandlimited_osc() {
    let mut rt = page("https://audio-dsp-r3.test/");
    eval(
        &mut rt,
        r#"
        var r3 = {};
        function errName(fn) {
            try { fn(); return 'none'; } catch (e) { return e.name; }
        }

        // 1. Reverse playback with nonzero loopStart wraps at loopStart (repeats [2, 1]).
        var ctxRev = new OfflineAudioContext(1, 6, 3000);
        var revBuf = ctxRev.createBuffer(1, 4, 3000);
        revBuf.getChannelData(0).set([9, 1, 2, 9]);
        var revSrc = ctxRev.createBufferSource();
        revSrc.buffer = revBuf;
        revSrc.loop = true;
        revSrc.loopStart = 1 / 3000;
        revSrc.loopEnd = 3 / 3000;
        revSrc.playbackRate.value = -1;
        revSrc.connect(ctxRev.destination);
        revSrc.start(0, 2 / 3000);
        ctxRev.startRendering().then(function(out) {
            r3.revLoop = Array.from(out.getChannelData(0)).map(x => Math.round(x)).join(',');
        });

        // Also check forward playback entering [1, 3) from offset 0 -> [9, 1, 2, 1, 2, 1].
        var ctxFwd = new OfflineAudioContext(1, 6, 3000);
        var fwdBuf = ctxFwd.createBuffer(1, 4, 3000);
        fwdBuf.getChannelData(0).set([9, 1, 2, 9]);
        var fwdSrc = ctxFwd.createBufferSource();
        fwdSrc.buffer = fwdBuf;
        fwdSrc.loop = true;
        fwdSrc.loopStart = 1 / 3000;
        fwdSrc.loopEnd = 3 / 3000;
        fwdSrc.connect(ctxFwd.destination);
        fwdSrc.start(0, 0);
        ctxFwd.startRendering().then(function(out) {
            r3.fwdLoop = Array.from(out.getChannelData(0)).map(x => Math.round(x)).join(',');
        });

        // 2. Numeric AudioNode.disconnect(output) overload + range validation.
        var ctxDisc = new OfflineAudioContext(1, 16, 3000);
        var discOsc = ctxDisc.createOscillator();
        var discSrc = ctxDisc.createBufferSource();
        var discGain = ctxDisc.createGain();
        var oneBuf = ctxDisc.createBuffer(1, 16, 3000);
        oneBuf.getChannelData(0).fill(1);
        discSrc.buffer = oneBuf;
        discOsc.connect(discGain);
        discSrc.connect(discGain);
        discGain.connect(ctxDisc.destination);
        discOsc.start(0);
        discSrc.start(0);
        discOsc.disconnect(0);
        discSrc.disconnect(0);
        discGain.disconnect(0);
        r3.discErrors = [
            errName(() => discOsc.disconnect(1)),
            errName(() => discOsc.disconnect(-1)),
            errName(() => ctxDisc.destination.disconnect(0)),
            errName(() => discOsc.disconnect(null)),
            errName(() => discOsc.disconnect({})),
            errName(() => discOsc.disconnect(0, 0))
        ].join('|');
        ctxDisc.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var peak = 0;
            for (var i = 0; i < d.length; i++) peak = Math.max(peak, Math.abs(d[i]));
            r3.discSilence = (peak === 0);
        });

        // 3. Fractional start() and stop() scheduling times (BufferSource & Oscillator).
        var ctxStartFrac = new OfflineAudioContext(1, 4, 3000);
        var constBuf = ctxStartFrac.createBuffer(1, 4, 3000);
        constBuf.getChannelData(0).fill(1);
        var sfSrc = ctxStartFrac.createBufferSource();
        sfSrc.buffer = constBuf;
        sfSrc.connect(ctxStartFrac.destination);
        sfSrc.start(0.5 / 3000);
        ctxStartFrac.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r3.bufStartFrac = [d[0], d[1], d[2], d[3]].join(',');
        });

        var ctxStopFrac = new OfflineAudioContext(1, 4, 3000);
        var stBuf = ctxStopFrac.createBuffer(1, 4, 3000);
        stBuf.getChannelData(0).fill(1);
        var stSrc = ctxStopFrac.createBufferSource();
        stSrc.buffer = stBuf;
        stSrc.connect(ctxStopFrac.destination);
        stSrc.start(0);
        stSrc.stop(0.5 / 3000);
        ctxStopFrac.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r3.bufStopFrac = [d[0], d[1], d[2], d[3]].join(',');
        });

        var ctxOscFrac = new OfflineAudioContext(1, 4, 4000);
        var oscFrac = ctxOscFrac.createOscillator();
        oscFrac.type = 'sine';
        oscFrac.frequency.value = 1000;
        oscFrac.connect(ctxOscFrac.destination);
        oscFrac.start(0.5 / 4000);
        oscFrac.stop(2.5 / 4000);
        ctxOscFrac.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var s = Math.SQRT1_2;
            r3.oscFrac = [
                d[0] === 0,
                Math.abs(d[1] - s) < 1e-5,
                Math.abs(d[2] - s) < 1e-5,
                d[3] === 0
            ].join('|');
        });

        // 4. `ended` event dispatching for natural buffer exhaustion and explicit stops,
        //    ordered before `complete`, and NOT firing for sources still active at render end.
        var ctxEnd = new OfflineAudioContext(1, 64, 3000);
        var eventsOrder = [];
        var shortBuf = ctxEnd.createBuffer(1, 10, 3000);
        shortBuf.getChannelData(0).fill(0.5);
        var longBuf = ctxEnd.createBuffer(1, 200, 3000);
        longBuf.getChannelData(0).fill(0.5);

        var sShort = ctxEnd.createBufferSource();
        sShort.buffer = shortBuf;
        sShort.connect(ctxEnd.destination);
        sShort.onended = function(e) { eventsOrder.push('short-prop:' + e.type); };
        sShort.addEventListener('ended', function(e) { eventsOrder.push('short-ev:' + e.type); });
        sShort.start(0);

        var oscStop = ctxEnd.createOscillator();
        oscStop.connect(ctxEnd.destination);
        oscStop.onended = function(e) { eventsOrder.push('osc-stop:' + e.type); };
        oscStop.start(0);
        oscStop.stop(20 / 3000);

        var sLong = ctxEnd.createBufferSource();
        sLong.buffer = longBuf;
        sLong.connect(ctxEnd.destination);
        sLong.onended = function() { eventsOrder.push('long-should-not-fire'); };
        sLong.start(0);

        var oscRun = ctxEnd.createOscillator();
        oscRun.connect(ctxEnd.destination);
        oscRun.onended = function() { eventsOrder.push('osc-run-should-not-fire'); };
        oscRun.start(0);

        ctxEnd.oncomplete = function() {
            eventsOrder.push('complete');
            r3.endedOrder = eventsOrder.join('|');
        };
        ctxEnd.startRendering().then(function() {
            eventsOrder.push('promise');
        });

        // 5. Band-limited oscillators: 1000 Hz square/sawtooth/triangle at 3000 Hz have zero DC
        //    (no aliasing); 100 Hz at 48000 Hz exercises FFT wavetable path with zero DC;
        //    >= Nyquist outputs exact silence.
        function renderOscStats(type, freq, sr, len) {
            var c = new OfflineAudioContext(1, len, sr);
            var o = c.createOscillator();
            o.type = type;
            o.frequency.value = freq;
            o.connect(c.destination);
            o.start(0);
            return c.startRendering().then(function(out) {
                var d = out.getChannelData(0);
                var sum = 0, peak = 0;
                for (var i = 0; i < d.length; i++) {
                    sum += d[i];
                    peak = Math.max(peak, Math.abs(d[i]));
                }
                return { mean: sum / d.length, peak: peak, d0: d[0], d1: d[1], d2: d[2] };
            });
        }
        renderOscStats('square', 1000, 3000, 3000).then(function(s) {
            // Fixed W3C built-in square wave normalization factor (~1 / 1.17898).
            var expected = ((4 / Math.PI) / 1.17898) * Math.sin(2 * Math.PI / 3);
            r3.sq1k = [
                Math.abs(s.mean) < 1e-5,
                Math.abs(s.d0) < 1e-6,
                Math.abs(s.d1 - expected) < 1e-3,
                Math.abs(s.d2 + expected) < 1e-3
            ].join('|');
        });
        renderOscStats('sawtooth', 1000, 3000, 3000).then(function(s) {
            r3.saw1k = [Math.abs(s.mean) < 1e-5, s.peak > 0.4 && s.peak < 0.55].join('|');
        });
        renderOscStats('triangle', 1000, 3000, 3000).then(function(s) {
            r3.tri1k = [Math.abs(s.mean) < 1e-5, s.peak > 0.6 && s.peak < 0.8].join('|');
        });
        renderOscStats('square', 100, 48000, 4800).then(function(s) {
            r3.sqWavetable = [Math.abs(s.mean) < 1e-4, s.peak > 0.95 && s.peak <= 1.02].join('|');
        });
        renderOscStats('square', 1500, 3000, 300).then(function(s) {
            r3.sqNyquist = (s.peak === 0);
        });
        "#,
    );
    rt.drain_microtasks();
    rt.tick_timers_and_raf();

    assert_eq!(eval(&mut rt, "r3.revLoop"), "2,1,2,1,2,1");
    assert_eq!(eval(&mut rt, "r3.fwdLoop"), "9,1,2,1,2,1");
    assert_eq!(
        eval(&mut rt, "r3.discErrors"),
        "IndexSizeError|IndexSizeError|IndexSizeError|TypeError|TypeError|TypeError"
    );
    assert_eq!(eval(&mut rt, "r3.discSilence"), "true");
    assert_eq!(eval(&mut rt, "r3.bufStartFrac"), "0,1,1,1");
    assert_eq!(eval(&mut rt, "r3.bufStopFrac"), "1,0,0,0");
    assert_eq!(eval(&mut rt, "r3.oscFrac"), "true|true|true|true");
    assert_eq!(
        eval(&mut rt, "r3.endedOrder"),
        "short-prop:ended|short-ev:ended|osc-stop:ended|promise|complete"
    );
    assert_eq!(eval(&mut rt, "r3.sq1k"), "true|true|true|true");
    assert_eq!(eval(&mut rt, "r3.saw1k"), "true|true");
    assert_eq!(eval(&mut rt, "r3.tri1k"), "true|true");
    assert_eq!(eval(&mut rt, "r3.sqWavetable"), "true|true");
    assert_eq!(eval(&mut rt, "r3.sqNyquist"), "true");
}

#[test]
fn offline_audio_dsp_curve_cancel_breakpoints_and_node_channel_config() {
    let mut rt = page("https://audio-dsp-r4.test/");
    eval(
        &mut rt,
        r#"
        var r4 = {};
        function errName(fn) {
            try { fn(); return 'none'; } catch (e) { return e.name; }
        }

        // 1. cancelAndHoldAtTime() on a SetValueCurve preserves exact breakpoints before cancelTime.
        var ctxCurve = new OfflineAudioContext(1, 4000, 4000);
        var oneBuf = ctxCurve.createBuffer(1, 4000, 4000);
        oneBuf.getChannelData(0).fill(1.0);
        var cSrc = ctxCurve.createBufferSource();
        cSrc.buffer = oneBuf;
        var cGain = ctxCurve.createGain();
        cGain.gain.setValueCurveAtTime([0, 1, 0], 0, 1);
        cGain.gain.cancelAndHoldAtTime(0.75);
        cSrc.connect(cGain).connect(ctxCurve.destination);
        cSrc.start(0);
        ctxCurve.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r4.curveCancel = [
                Math.abs(d[0] - 0.0) < 1e-5,
                Math.abs(d[1000] - 0.5) < 1e-4,
                Math.abs(d[2000] - 1.0) < 1e-4,
                Math.abs(d[3000] - 0.5) < 1e-4,
                Math.abs(d[3600] - 0.5) < 1e-4
            ].join('|');
        });

        // 2. Stereo left-only [1, 0] -> GainNode(channelCount=1, channelCountMode='explicit') -> stereo dest
        //    must speaker-downmix to mono 0.5 and then speaker-upmix to stereo [0.5, 0.5].
        var ctxMono = new OfflineAudioContext(2, 4, 3000);
        var stBuf = ctxMono.createBuffer(2, 4, 3000);
        stBuf.getChannelData(0).fill(1.0);
        stBuf.getChannelData(1).fill(0.0);
        var stSrc = ctxMono.createBufferSource();
        stSrc.buffer = stBuf;
        var monoGain = ctxMono.createGain();
        monoGain.channelCount = 1;
        monoGain.channelCountMode = 'explicit';
        stSrc.connect(monoGain).connect(ctxMono.destination);
        stSrc.start(0);
        ctxMono.startRendering().then(function(out) {
            r4.explicitMono = [
                Math.abs(out.getChannelData(0)[0] - 0.5) < 1e-5,
                Math.abs(out.getChannelData(1)[0] - 0.5) < 1e-5
            ].join('|');
        });

        // 3. Discrete channelInterpretation:
        //    - Stereo [1, 0] -> GainNode(1, 'explicit', 'discrete') drops ch1 -> mono [1.0]
        //    - -> stereo destination('discrete') pads ch1 with 0 -> [1.0, 0.0].
        var ctxDisc = new OfflineAudioContext(2, 4, 3000);
        var dBuf = ctxDisc.createBuffer(2, 4, 3000);
        dBuf.getChannelData(0).fill(1.0);
        dBuf.getChannelData(1).fill(0.25);
        var dSrc = ctxDisc.createBufferSource();
        dSrc.buffer = dBuf;
        var dGain = ctxDisc.createGain();
        dGain.channelCount = 1;
        dGain.channelCountMode = 'explicit';
        dGain.channelInterpretation = 'discrete';
        ctxDisc.destination.channelInterpretation = 'discrete';
        dSrc.connect(dGain).connect(ctxDisc.destination);
        dSrc.start(0);
        ctxDisc.startRendering().then(function(out) {
            r4.discreteMix = [
                Math.abs(out.getChannelData(0)[0] - 1.0) < 1e-5,
                Math.abs(out.getChannelData(1)[0] - 0.0) < 1e-5
            ].join('|');
        });

        // 4. clamped-max mode + accessor defaults & validation rules.
        var ctxClamp = new OfflineAudioContext(2, 4, 3000);
        var quadBuf = ctxClamp.createBuffer(4, 4, 3000);
        quadBuf.getChannelData(0).fill(1.0); // FL = 1, FR = SL = SR = 0
        var qSrc = ctxClamp.createBufferSource();
        qSrc.buffer = quadBuf;
        var clampGain = ctxClamp.createGain();
        clampGain.channelCount = 2;
        clampGain.channelCountMode = 'clamped-max';
        qSrc.connect(clampGain).connect(ctxClamp.destination);
        qSrc.start(0);
        ctxClamp.startRendering().then(function(out) {
            // 4 -> 2 speaker downmix: L = 0.5*(FL + SL) = 0.5, R = 0.5*(FR + SR) = 0.0
            r4.clampedQuad = [
                Math.abs(out.getChannelData(0)[0] - 0.5) < 1e-5,
                Math.abs(out.getChannelData(1)[0] - 0.0) < 1e-5
            ].join('|');
        });

        var g = ctxClamp.createGain();
        var comp = ctxClamp.createDynamicsCompressor();
        g.channelCountMode = 'bogus-mode';
        g.channelInterpretation = 'bogus-interp';
        r4.accessors = [
            g.channelCount,
            g.channelCountMode,
            g.channelInterpretation,
            comp.channelCount,
            comp.channelCountMode,
            ctxClamp.destination.channelCount,
            ctxClamp.destination.channelCountMode,
            errName(() => { g.channelCount = 0; }),
            errName(() => { g.channelCount = 33; }),
            errName(() => { comp.channelCount = 3; }),
            errName(() => { comp.channelCountMode = 'max'; }),
            errName(() => { ctxClamp.destination.channelCount = 1; }),
            errName(() => { ctxClamp.destination.channelCountMode = 'max'; })
        ].join('|');
        "#,
    );
    rt.drain_microtasks();

    assert_eq!(eval(&mut rt, "r4.curveCancel"), "true|true|true|true|true");
    assert_eq!(eval(&mut rt, "r4.explicitMono"), "true|true");
    assert_eq!(eval(&mut rt, "r4.discreteMix"), "true|true");
    assert_eq!(eval(&mut rt, "r4.clampedQuad"), "true|true");
    assert_eq!(
        eval(&mut rt, "r4.accessors"),
        "2|max|speakers|2|clamped-max|2|explicit|NotSupportedError|NotSupportedError|NotSupportedError|NotSupportedError|InvalidStateError|InvalidStateError"
    );
}

#[test]
fn offline_audio_param_value_setter_and_cancel_scheduled_values_curve() {
    let mut rt = page("https://audio-dsp-r5.test/");
    eval(
        &mut rt,
        r#"
        var r5 = {};
        function errName(fn) {
            try { fn(); return 'none'; } catch (e) { return e.name; }
        }

        // 1. Assigning AudioParam.value after setValueAtTime(0, 0) schedules on the timeline
        //    so rendering produces unity gain (not silence).
        var ctxVal = new OfflineAudioContext(1, 8, 3000);
        var buf1 = ctxVal.createBuffer(1, 8, 3000);
        buf1.getChannelData(0).fill(0.75);
        var s1 = ctxVal.createBufferSource();
        s1.buffer = buf1;
        var g1 = ctxVal.createGain();
        g1.gain.setValueAtTime(0, 0);
        var afterSetZero = g1.gain.value;
        g1.gain.value = 1;
        var afterAssignOne = g1.gain.value;
        r5.valRead = [
            afterSetZero,
            afterAssignOne,
            g1.gain.defaultValue,
            errName(() => { g1.gain.value = NaN; })
        ].join('|');
        s1.connect(g1).connect(ctxVal.destination);
        s1.start(0);
        ctxVal.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r5.valRender = [
                Math.abs(d[0] - 0.75) < 1e-5,
                Math.abs(d[7] - 0.75) < 1e-5
            ].join('|');
        });

        // 2. cancelScheduledValues(0.5) inside setValueCurveAtTime([0, 0], 0, 1) removes the
        //    spanning curve and restores intrinsic unity gain across the whole render.
        var ctxCan = new OfflineAudioContext(1, 3000, 3000);
        var buf2 = ctxCan.createBuffer(1, 3000, 3000);
        buf2.getChannelData(0).fill(0.5);
        var s2 = ctxCan.createBufferSource();
        s2.buffer = buf2;
        var g2 = ctxCan.createGain();
        g2.gain.setValueCurveAtTime([0, 0], 0, 1);
        g2.gain.cancelScheduledValues(0.5);
        s2.connect(g2).connect(ctxCan.destination);
        s2.start(0);
        ctxCan.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r5.cancelCurve = [
                Math.abs(d[0] - 0.5) < 1e-5,
                Math.abs(d[1500] - 0.5) < 1e-5,
                Math.abs(d[2999] - 0.5) < 1e-5
            ].join('|');
        });

        // 3. Per W3C `#dom-audioparam-cancelscheduledvalues`, cancelScheduledValues(0.5)
        //    at a curve's exact end boundary [0, 0.5] removes the curve (restoring intrinsic 1.0),
        //    while cancelScheduledValues(0.6) strictly after the end keeps the finished curve.
        var ctxEnd = new OfflineAudioContext(1, 3000, 3000);
        var bufEnd = ctxEnd.createBuffer(1, 3000, 3000);
        bufEnd.getChannelData(0).fill(1.0);
        var sEnd = ctxEnd.createBufferSource();
        sEnd.buffer = bufEnd;
        var gEnd = ctxEnd.createGain();
        gEnd.gain.setValueCurveAtTime([0, 2], 0, 0.5);
        gEnd.gain.cancelScheduledValues(0.5);
        sEnd.connect(gEnd).connect(ctxEnd.destination);
        sEnd.start(0);
        ctxEnd.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r5.cancelAtCurveEnd = [
                Math.abs(d[0] - 1.0) < 1e-5,
                Math.abs(d[1500] - 1.0) < 1e-5,
                Math.abs(d[2999] - 1.0) < 1e-5
            ].join('|');
        });

        var ctxKeep = new OfflineAudioContext(1, 3000, 3000);
        var buf3 = ctxKeep.createBuffer(1, 3000, 3000);
        buf3.getChannelData(0).fill(1.0);
        var s3 = ctxKeep.createBufferSource();
        s3.buffer = buf3;
        var g3 = ctxKeep.createGain();
        g3.gain.setValueCurveAtTime([0.25, 0.75], 0, 0.5);
        g3.gain.cancelScheduledValues(0.6);
        s3.connect(g3).connect(ctxKeep.destination);
        s3.start(0);
        ctxKeep.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r5.keepEndedCurve = [
                Math.abs(d[0] - 0.25) < 1e-4,
                Math.abs(d[750] - 0.5) < 1e-3,
                Math.abs(d[2000] - 0.75) < 1e-4
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();

    assert_eq!(eval(&mut rt, "r5.valRead"), "0|1|1|TypeError");
    assert_eq!(eval(&mut rt, "r5.valRender"), "true|true");
    assert_eq!(eval(&mut rt, "r5.cancelCurve"), "true|true|true");
    assert_eq!(eval(&mut rt, "r5.cancelAtCurveEnd"), "true|true|true");
    assert_eq!(eval(&mut rt, "r5.keepEndedCurve"), "true|true|true");
}

#[test]
fn offline_audio_same_time_ramps_krate_quanta_and_buffer_acquisition() {
    let mut rt = page("https://audio-dsp-r6.test/");
    eval(
        &mut rt,
        r#"
        var r6 = {};
        function errName(fn) {
            try { fn(); return 'none'; } catch (e) { return e.name; }
        }

        // 1. Rescheduling a linearRamp or exponentialRamp at the exact same endTime
        //    replaces the previous ramp instead of leaving the stale ramp ahead of it.
        var ctxLin = new OfflineAudioContext(1, 3000, 3000);
        var bLin = ctxLin.createBuffer(1, 3000, 3000);
        bLin.getChannelData(0).fill(1.0);
        var sLin = ctxLin.createBufferSource();
        sLin.buffer = bLin;
        var gLin = ctxLin.createGain();
        gLin.gain.setValueAtTime(0, 0);
        gLin.gain.linearRampToValueAtTime(1, 1);
        gLin.gain.linearRampToValueAtTime(2, 1);
        sLin.connect(gLin).connect(ctxLin.destination);
        sLin.start(0);
        ctxLin.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r6.sameTimeLin = [
                Math.abs(d[0] - 0.0) < 1e-5,
                Math.abs(d[1500] - 1.0) < 1e-3,
                Math.abs(d[2999] - (2 * 2999 / 3000)) < 1e-3
            ].join('|');
        });

        var ctxExp = new OfflineAudioContext(1, 3000, 3000);
        var bExp = ctxExp.createBuffer(1, 3000, 3000);
        bExp.getChannelData(0).fill(1.0);
        var sExp = ctxExp.createBufferSource();
        sExp.buffer = bExp;
        var gExp = ctxExp.createGain();
        gExp.gain.setValueAtTime(1, 0);
        gExp.gain.exponentialRampToValueAtTime(2, 1);
        gExp.gain.exponentialRampToValueAtTime(4, 1);
        sExp.connect(gExp).connect(ctxExp.destination);
        sExp.start(0);
        ctxExp.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r6.sameTimeExp = [
                Math.abs(d[0] - 1.0) < 1e-5,
                Math.abs(d[1500] - 2.0) < 1e-3
            ].join('|');
        });

        // 2. BufferSource playbackRate and detune are k-rate (128-frame quantum boundaries).
        var ctxK = new OfflineAudioContext(1, 200, 3000);
        var rampBuf = ctxK.createBuffer(1, 256, 3000);
        var rampData = rampBuf.getChannelData(0);
        for (var i = 0; i < 256; i++) rampData[i] = i;
        var sK = ctxK.createBufferSource();
        sK.buffer = rampBuf;
        sK.playbackRate.setValueAtTime(1, 0);
        sK.playbackRate.setValueAtTime(0, 1 / 3000);
        sK.connect(ctxK.destination);
        sK.start(0);
        ctxK.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r6.kRatePlayback = [
                d[0] === 0,
                d[64] === 64,
                d[127] === 127,
                d[128] === 128,
                d[199] === 128
            ].join('|');
        });

        // Also verify AudioParam.automationRate defaults and fixed k-rate enforcement.
        var compK = ctxK.createDynamicsCompressor();
        var gainK = ctxK.createGain();
        gainK.automationRateTest = gainK.gain.automationRate;
        gainK.gain.automationRate = 'k-rate';
        r6.autoRates = [
            sK.playbackRate.automationRate,
            sK.detune.automationRate,
            compK.threshold.automationRate,
            gainK.automationRateTest,
            gainK.gain.automationRate,
            errName(() => { sK.playbackRate.automationRate = 'a-rate'; }),
            errName(() => { compK.ratio.automationRate = 'a-rate'; })
        ].join('|');

        // 3. Buffer content acquisition at start() per W3C `#acquire-the-content`:
        //    - copyToChannel(zeros) after start() must NOT alter already-started source.
        //    - Starting a source after `getChannelData()` detaches the previously exposed
        //      Float32Array and attaches replacement storage, so writes through the old view
        //      do NOT alter either the first source or a second source started afterward.
        //    - Fetching a fresh `getChannelData()` view returns the new replacement storage,
        //      and mutating that new view affects only subsequently started sources.
        var ctxAcq = new OfflineAudioContext(1, 8, 3000);
        var acqBuf1 = ctxAcq.createBuffer(1, 8, 3000);
        acqBuf1.copyToChannel(new Float32Array(8).fill(1.0), 0);
        var sAcq1 = ctxAcq.createBufferSource();
        sAcq1.buffer = acqBuf1;
        sAcq1.connect(ctxAcq.destination);
        sAcq1.start(0);
        acqBuf1.copyToChannel(new Float32Array(8).fill(0.0), 0);

        var acqBuf2 = ctxAcq.createBuffer(1, 8, 3000);
        var ch2Old = acqBuf2.getChannelData(0);
        var ch2OldBuf = ch2Old.buffer;
        ch2Old.fill(0.5);
        var sAcq2 = ctxAcq.createBufferSource();
        sAcq2.buffer = acqBuf2;
        sAcq2.connect(ctxAcq.destination);
        sAcq2.start(0);
        // Old view is now detached; .fill() throws TypeError and indexed writes are no-ops,
        // so neither alters acqBuf2 for sAcq3.
        var oldDetached = ch2Old.length === 0
            && ch2OldBuf.detached === true
            && errName(() => ch2Old.fill(0.25)) === 'TypeError';
        ch2Old[0] = 99;
        var sAcq3 = ctxAcq.createBufferSource();
        sAcq3.buffer = acqBuf2;
        sAcq3.connect(ctxAcq.destination);
        sAcq3.start(0);

        // Fresh getChannelData(0) returns new attached replacement storage with 0.5.
        var ch2New = acqBuf2.getChannelData(0);
        var freshReplaced = ch2New !== ch2Old
            && ch2New instanceof Float32Array
            && ch2New.length === 8
            && ch2New[0] === 0.5
            && acqBuf2.getChannelData(0) === ch2New;
        ch2New.fill(0.25);
        var sAcq4 = ctxAcq.createBufferSource();
        sAcq4.buffer = acqBuf2;
        sAcq4.connect(ctxAcq.destination);
        sAcq4.start(0);
        var newDetachedAfter4 = ch2New.length === 0 && ch2New.buffer.detached === true;

        // Also check AudioBufferSourceNode.buffer setter validation.
        r6.bufSetterErr = [
            errName(() => { sAcq1.buffer = acqBuf2; }),
            errName(() => { sAcq1.buffer = {}; })
        ].join('|');

        ctxAcq.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            // sAcq1 (1.0) + sAcq2 (0.5) + sAcq3 (0.5) + sAcq4 (0.25) = 2.25
            r6.acquired = [
                oldDetached,
                freshReplaced,
                newDetachedAfter4,
                Math.abs(d[0] - 2.25) < 1e-5,
                Math.abs(d[7] - 2.25) < 1e-5
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();

    assert_eq!(eval(&mut rt, "r6.sameTimeLin"), "true|true|true");
    assert_eq!(eval(&mut rt, "r6.sameTimeExp"), "true|true");
    assert_eq!(
        eval(&mut rt, "r6.kRatePlayback"),
        "true|true|true|true|true"
    );
    assert_eq!(
        eval(&mut rt, "r6.autoRates"),
        "k-rate|k-rate|k-rate|a-rate|k-rate|InvalidStateError|InvalidStateError"
    );
    assert_eq!(eval(&mut rt, "r6.bufSetterErr"), "InvalidStateError|TypeError");
    assert_eq!(eval(&mut rt, "r6.acquired"), "true|true|true|true|true");
}

#[test]
fn offline_audio_disconnected_automation_ended_and_compressor_lookahead() {
    let mut rt = page("https://audio-dsp-r7.test/");
    eval(
        &mut rt,
        r#"
        var r7 = {};

        // 1. Disconnected BufferSource with playbackRate automated to 0 must NOT fire `ended`,
        //    whereas one whose playbackRate resumes at 2x at t=0.5s MUST fire `ended` around 0.75s.
        var ctxDisc = new OfflineAudioContext(1, 3000, 3000);
        var halfSec = ctxDisc.createBuffer(1, 1500, 3000);
        halfSec.getChannelData(0).fill(0.5);
        var discEvents = [];

        var pausedSrc = ctxDisc.createBufferSource();
        pausedSrc.buffer = halfSec;
        pausedSrc.playbackRate.setValueAtTime(0, 0);
        pausedSrc.onended = function() { discEvents.push('paused-should-not-fire'); };
        pausedSrc.start(0);

        var resumedSrc = ctxDisc.createBufferSource();
        resumedSrc.buffer = halfSec;
        resumedSrc.playbackRate.setValueAtTime(0, 0);
        resumedSrc.playbackRate.setValueAtTime(2, 0.5);
        resumedSrc.onended = function() { discEvents.push('resumed-ended'); };
        resumedSrc.start(0);

        ctxDisc.startRendering().then(function() {
            r7.discEnded = discEvents.join('|');
        });

        // 2. DynamicsCompressorNode applies the W3C 6 ms look-ahead delay (18 samples at 3000 Hz):
        //    impulse at frame 0 with ratio=1 emerges at frame 18, not frame 0.
        var ctxComp = new OfflineAudioContext(1, 40, 3000);
        var impBuf = ctxComp.createBuffer(1, 40, 3000);
        impBuf.getChannelData(0)[0] = 1.0;
        var impSrc = ctxComp.createBufferSource();
        impSrc.buffer = impBuf;
        var comp = ctxComp.createDynamicsCompressor();
        comp.ratio.value = 1;
        comp.threshold.value = 0;
        impSrc.connect(comp).connect(ctxComp.destination);
        impSrc.start(0);
        ctxComp.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var preZero = true, postZero = true;
            for (var i = 0; i < 18; i++) if (d[i] !== 0) preZero = false;
            for (var j = 19; j < 40; j++) if (d[j] !== 0) postZero = false;
            r7.compDelay = [preZero, Math.abs(d[18] - 1.0) < 1e-5, postZero].join('|');
        });
        "#,
    );
    rt.drain_microtasks();

    assert_eq!(eval(&mut rt, "r7.discEnded"), "resumed-ended");
    assert_eq!(eval(&mut rt, "r7.compDelay"), "true|true|true");
}

#[test]
fn offline_audio_inactive_source_channels_gc_disconnected_nan_param_and_cursor_perf() {
    let mut rt = page("https://audio-dsp-r8.test/");
    eval(
        &mut rt,
        r#"
        var r8 = {};

        // 1. Inactive multichannel source (scheduled beyond render interval) collapses to
        //    single-channel silence so downstream `max` GainNode does NOT upmix mono to 5.1.
        var ctxInact = new OfflineAudioContext(2, 384, 3000);
        var mono1 = ctxInact.createBuffer(1, 384, 3000);
        mono1.getChannelData(0).fill(1.0);
        var sMono = ctxInact.createBufferSource();
        sMono.buffer = mono1;
        var sixCh = ctxInact.createBuffer(6, 128, 3000);
        var sLate = ctxInact.createBufferSource();
        sLate.buffer = sixCh;
        var gMix = ctxInact.createGain();
        sMono.connect(gMix);
        sLate.connect(gMix);
        gMix.connect(ctxInact.destination);
        sMono.start(0);
        sLate.start(10); // well past render duration -> must stay 1-channel silence
        ctxInact.startRendering().then(function(out) {
            var l = out.getChannelData(0), r = out.getChannelData(1);
            r8.inactiveMax = [
                Math.abs(l[0] - 1.0) < 1e-5,
                Math.abs(r[0] - 1.0) < 1e-5,
                Math.abs(l[256] - 1.0) < 1e-5,
                Math.abs(r[256] - 1.0) < 1e-5
            ].join('|');
        });

        // Also test a 6-ch source active ONLY during quantum 1 (128..256):
        // quantum 0 -> [1, 1], quantum 1 -> [SQRT1_2, SQRT1_2], quantum 2 -> [1, 1].
        var ctxMid = new OfflineAudioContext(2, 384, 3000);
        var mono2 = ctxMid.createBuffer(1, 384, 3000);
        mono2.getChannelData(0).fill(1.0);
        var sm2 = ctxMid.createBufferSource();
        sm2.buffer = mono2;
        var sMid = ctxMid.createBufferSource();
        sMid.buffer = ctxMid.createBuffer(6, 128, 3000);
        var gMid = ctxMid.createGain();
        sm2.connect(gMid);
        sMid.connect(gMid);
        gMid.connect(ctxMid.destination);
        sm2.start(0);
        sMid.start(128 / 3000);
        ctxMid.startRendering().then(function(out) {
            var l = out.getChannelData(0), r = out.getChannelData(1);
            var s = Math.SQRT1_2;
            r8.midActive = [
                Math.abs(l[0] - 1.0) < 1e-5 && Math.abs(r[0] - 1.0) < 1e-5,
                Math.abs(l[128] - s) < 1e-4 && Math.abs(r[128] - s) < 1e-4,
                Math.abs(l[256] - 1.0) < 1e-5 && Math.abs(r[256] - 1.0) < 1e-5
            ].join('|');
        });

        // 2. Disconnected started source with `onended` survives GC before startRendering().
        globalThis._gcDiscCtx = new OfflineAudioContext(1, 64, 3000);
        globalThis._gcDiscFired = false;
        (function() {
            var b = _gcDiscCtx.createBuffer(1, 10, 3000);
            b.getChannelData(0).fill(0.5);
            var s = _gcDiscCtx.createBufferSource();
            s.buffer = b;
            s.onended = function() { globalThis._gcDiscFired = true; };
            s.start(0); // intentionally disconnected and local ref dropped
        })();

        // 3. NaN AudioParam modulator sum substitutes parameter's `defaultValue` (a-rate & k-rate).
        var ctxNan = new OfflineAudioContext(1, 256, 3000);
        var halfBuf = ctxNan.createBuffer(1, 256, 3000);
        halfBuf.getChannelData(0).fill(0.5);
        var nanBuf = ctxNan.createBuffer(1, 256, 3000);
        nanBuf.getChannelData(0).fill(NaN);

        var sSig = ctxNan.createBufferSource();
        sSig.buffer = halfBuf;
        var sNan = ctxNan.createBufferSource();
        sNan.buffer = nanBuf;
        var gNan = ctxNan.createGain();
        gNan.gain.value = 0.25; // defaultValue is 1.0, NOT 0.25!
        sSig.connect(gNan).connect(ctxNan.destination);
        sNan.connect(gNan.gain);
        sSig.start(0);
        sNan.start(0);
        ctxNan.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r8.nanARate = [
                Number.isFinite(d[0]) && Math.abs(d[0] - 0.5) < 1e-5,
                Number.isFinite(d[255]) && Math.abs(d[255] - 0.5) < 1e-5
            ].join('|');
        });

        var ctxNanK = new OfflineAudioContext(1, 256, 3000);
        var sSigK = ctxNanK.createBufferSource();
        sSigK.buffer = halfBuf;
        var sNanK = ctxNanK.createBufferSource();
        sNanK.buffer = nanBuf;
        var gNanK = ctxNanK.createGain();
        gNanK.gain.automationRate = 'k-rate';
        gNanK.gain.value = 0.25;
        sSigK.connect(gNanK).connect(ctxNanK.destination);
        sNanK.connect(gNanK.gain);
        sSigK.start(0);
        sNanK.start(0);
        ctxNanK.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r8.nanKRate = [
                Number.isFinite(d[0]) && Math.abs(d[0] - 0.5) < 1e-5,
                Number.isFinite(d[200]) && Math.abs(d[200] - 0.5) < 1e-5
            ].join('|');
        });

        // 4. Heavy automation timeline (4000 events across 8000 samples) renders accurately in O(N+E).
        var ctxMany = new OfflineAudioContext(1, 8000, 8000);
        var onesMany = ctxMany.createBuffer(1, 8000, 8000);
        onesMany.getChannelData(0).fill(1.0);
        var sMany = ctxMany.createBufferSource();
        sMany.buffer = onesMany;
        var gMany = ctxMany.createGain();
        for (var k = 0; k < 4000; k++) {
            gMany.gain.setValueAtTime((k + 1) / 4000, k / 4000);
        }
        sMany.connect(gMany).connect(ctxMany.destination);
        sMany.start(0);
        ctxMany.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            r8.manyEvents = [
                Math.abs(d[0] - (1 / 4000)) < 1e-5,
                Math.abs(d[4000] - (2001 / 4000)) < 1e-4,
                Math.abs(d[7999] - 1.0) < 1e-4
            ].join('|');
        });
        "#,
    );
    // Force GC BEFORE startRendering() on `_gcDiscCtx` to verify disconnected scheduled source retention.
    rt.collect_garbage();
    eval(&mut rt, "_gcDiscCtx.startRendering();");
    rt.drain_microtasks();

    assert_eq!(eval(&mut rt, "r8.inactiveMax"), "true|true|true|true");
    assert_eq!(eval(&mut rt, "r8.midActive"), "true|true|true");
    assert_eq!(eval(&mut rt, "_gcDiscFired"), "true");
    assert_eq!(eval(&mut rt, "r8.nanARate"), "true|true");
    assert_eq!(eval(&mut rt, "r8.nanKRate"), "true|true");
    assert_eq!(eval(&mut rt, "r8.manyEvents"), "true|true|true");
}

#[test]
fn child_iframe_realm_isolates_media_session_capabilities_and_offline_audio() {
    let mut rt = page("https://realm-media.test/");
    eval(
        &mut rt,
        r#"
        var rm = {};
        var f = document.createElement('iframe');
        document.body.appendChild(f);
        var cw = f.contentWindow;

        // MediaSession state is isolated per realm.
        navigator.mediaSession.playbackState = 'paused';
        cw.navigator.mediaSession.playbackState = 'playing';
        cw.navigator.mediaSession.metadata = new cw.MediaMetadata({ title: 'Child Track' });
        rm.session = [
            navigator.mediaSession !== cw.navigator.mediaSession,
            navigator.mediaSession.playbackState,
            cw.navigator.mediaSession.playbackState,
            navigator.mediaSession.metadata === null,
            cw.navigator.mediaSession.metadata.title
        ].join('|');

        // Child OfflineAudioContext creates AudioBuffer & Float32Array in child realm.
        var childOff = new cw.OfflineAudioContext(1, 8, 3000);
        var b = childOff.createBuffer(1, 8, 3000);
        b.getChannelData(0).fill(0.5);
        var s = childOff.createBufferSource();
        s.buffer = b;
        s.connect(childOff.destination);
        s.start(0);
        var childEvOk = false;
        childOff.oncomplete = function(e) {
            rm.childEvOk = (e instanceof cw.OfflineAudioCompletionEvent) && !(e instanceof OfflineAudioCompletionEvent);
        };
        childOff.startRendering().then(function(out) {
            var ch = out.getChannelData(0);
            rm.audio = [
                out instanceof cw.AudioBuffer,
                !(out instanceof AudioBuffer),
                ch instanceof cw.Float32Array,
                !(ch instanceof Float32Array),
                Math.abs(ch[0] - 0.5) < 1e-5
            ].join('|');
        });

        // Child MediaCapabilities & NavigatorUAData work in child realm.
        cw.navigator.mediaCapabilities.decodingInfo({
            type: 'file',
            audio: { contentType: 'audio/wav' }
        }).then(function(info) {
            rm.mc = info.supported;
        });
        cw.navigator.userAgentData.getHighEntropyValues(['platformVersion']).then(function(v) {
            rm.ua = [Object.keys(v).sort().join(','), v.platformVersion].join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    rt.tick_timers_and_raf();

    assert_eq!(
        eval(&mut rt, "rm.session"),
        "true|paused|playing|true|Child Track"
    );
    assert_eq!(
        eval(&mut rt, "rm.audio"),
        "true|true|true|true|true"
    );
    assert_eq!(eval(&mut rt, "rm.childEvOk"), "true");
    assert_eq!(eval(&mut rt, "rm.mc"), "true");
    assert_eq!(
        eval(&mut rt, "rm.ua"),
        "brands,mobile,platform,platformVersion|19.0.0"
    );
}

#[test]
fn offline_audio_biquad_preserves_multichannel_tail_after_source_ends() {
    let mut rt = page("https://audio.example/biquad-tail");
    eval(
        &mut rt,
        r#"
        window.__bq = {};
        function renderImpulse(impulseCh, explicitStereo) {
            var ctx = new OfflineAudioContext(2, 256, 3000);
            var buf = ctx.createBuffer(2, 128, 3000);
            buf.getChannelData(impulseCh)[127] = 1.0;
            var src = ctx.createBufferSource();
            src.buffer = buf;
            var bq = ctx.createBiquadFilter();
            if (explicitStereo) {
                bq.channelCount = 2;
                bq.channelCountMode = 'explicit';
            }
            var gain = ctx.createGain();
            src.connect(bq);
            bq.connect(gain);
            gain.connect(ctx.destination);
            src.start(0);
            return ctx.startRendering();
        }
        Promise.all([
            renderImpulse(1, false),
            renderImpulse(1, true),
            renderImpulse(0, false)
        ]).then(function(arr) {
            var autoR = arr[0], expR = arr[1], autoL = arr[2];
            var aR0 = autoR.getChannelData(0), aR1 = autoR.getChannelData(1);
            var eR1 = expR.getChannelData(1);
            var aL0 = autoL.getChannelData(0), aL1 = autoL.getChannelData(1);
            var maxDiff = 0;
            for (var i = 0; i < 256; i++) {
                maxDiff = Math.max(maxDiff, Math.abs(aR1[i] - eR1[i]));
            }
            var maxLeakL = 0, maxLeakR = 0;
            for (var i = 128; i < 256; i++) {
                maxLeakL = Math.max(maxLeakL, Math.abs(aR0[i]));
                maxLeakR = Math.max(maxLeakR, Math.abs(aL1[i]));
            }
            window.__bq.ok = [
                aR1[128] > 0.25,
                aR1[129] > 0.35,
                maxDiff < 1e-6,
                maxLeakL === 0,
                aL0[128] > 0.25,
                aL0[129] > 0.35,
                maxLeakR === 0
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__bq.ok"),
        "true|true|true|true|true|true|true"
    );
}

#[test]
fn fast_active_work_includes_child_realm_messages_and_performance_observers() {
    let mut rt = page("https://fastwork.example/");
    eval(
        &mut rt,
        r#"
        window.__fw = { msgs: [], marks: [] };
        var f = document.createElement('iframe');
        document.body.appendChild(f);
        window.__cw = f.contentWindow;
        __cw.addEventListener('message', function(e) { window.__fw.msgs.push(e.data); });
        new __cw.PerformanceObserver(function(list) {
            list.getEntries().forEach(function(entry) { window.__fw.marks.push(entry.name); });
        }).observe({ entryTypes: ['mark'] });
        "#,
    );
    rt.tick_timers_and_raf();
    assert!(!rt.has_fast_active_work(Duration::from_millis(50)));

    // Queued cross-frame postMessage must trigger fast active work.
    eval(&mut rt, "__cw.postMessage('ping', '*');");
    assert!(
        rt.has_fast_active_work(Duration::from_millis(50)),
        "queued child-realm postMessage must mark has_fast_active_work"
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "window.__fw.msgs.join(',')"), "ping");
    assert!(!rt.has_fast_active_work(Duration::from_millis(50)));

    // Queued child-realm PerformanceObserver delivery must trigger fast active work.
    eval(&mut rt, "__cw.performance.mark('child-step');");
    assert!(
        rt.has_fast_active_work(Duration::from_millis(50)),
        "pending child-realm PerformanceObserver must mark has_fast_active_work"
    );
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "window.__fw.marks.join(',')"), "child-step");
    assert!(!rt.has_fast_active_work(Duration::from_millis(50)));
}

#[test]
fn closed_audio_context_releases_disconnected_started_sources_for_gc() {
    let mut rt = page("https://audio.example/gc-close");
    eval(
        &mut rt,
        r#"
        window.__ac = new AudioContext();
        window.__weak = {};
        (function() {
            var buf = __ac.createBuffer(1, 32, 48000);
            var src = __ac.createBufferSource();
            src.buffer = buf;
            src.start(0);
            var osc = __ac.createOscillator();
            osc.start(0);
            window.__weak.buf = new WeakRef(buf);
            window.__weak.src = new WeakRef(src);
            window.__weak.osc = new WeakRef(osc);
        })();
        __ac.close();

        // Also ensure OfflineAudioContext does not retain sources started after startRendering().
        window.__off = new OfflineAudioContext(1, 16, 3000);
        window.__offDone = false;
        __off.startRendering().then(function() {
            window.__offDone = true;
            (function() {
                var late = __off.createOscillator();
                late.start(0);
                window.__weak.late = new WeakRef(late);
            })();
        });
        "#,
    );
    rt.drain_microtasks();
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "window.__offDone"), "true");
    assert_eq!(
        eval(
            &mut rt,
            "[__ac.state, __weak.buf.deref() === undefined, __weak.src.deref() === undefined, __weak.osc.deref() === undefined, __weak.late.deref() === undefined].join('|')"
        ),
        "closed|true|true|true|true"
    );
}

#[test]
fn offline_audio_loop_offset_clamp_param_nominal_clamp_and_osc_normalization() {
    let mut rt = page("https://audio.example/r11");
    eval(
        &mut rt,
        r#"
        window.__r11 = {};

        // 1. Initial loop offset beyond loopEnd clamps to loopEnd (wrapping to loopStart).
        var cLoop = new OfflineAudioContext(1, 6, 3000);
        var lBuf = cLoop.createBuffer(1, 5, 3000);
        lBuf.getChannelData(0).set([9, 1, 2, 9, 9]);
        var lSrc = cLoop.createBufferSource();
        lSrc.buffer = lBuf;
        lSrc.loop = true;
        lSrc.loopStart = 1 / 3000;
        lSrc.loopEnd = 3 / 3000;
        lSrc.connect(cLoop.destination);
        lSrc.start(0, 4 / 3000);
        cLoop.startRendering().then(function(out) {
            window.__r11.loopClamp = Array.from(out.getChannelData(0)).map(x => Math.round(x)).join(',');
        });

        // 2. Simple AudioParam clamping across a-rate, k-rate, and constant fast-path.
        function renderClampedGain(rateMode, withMod) {
            var c = new OfflineAudioContext(1, 16, 3000);
            var one = c.createBuffer(1, 16, 3000);
            one.getChannelData(0).fill(1.0);
            var src = c.createBufferSource();
            src.buffer = one;
            var g = c.createGain();
            g.gain.automationRate = rateMode;
            if (withMod) {
                g.gain.value = 3e38;
                var mBuf = c.createBuffer(1, 16, 3000);
                mBuf.getChannelData(0).fill(3e38);
                var mSrc = c.createBufferSource();
                mSrc.buffer = mBuf;
                mSrc.connect(g.gain);
                mSrc.start(0);
            } else {
                g.gain.value = 1e40;
            }
            src.connect(g);
            g.connect(c.destination);
            src.start(0);
            return c.startRendering().then(function(out) {
                var v = out.getChannelData(0)[0];
                return Number.isFinite(v) && v === g.gain.maxValue;
            });
        }
        Promise.all([
            renderClampedGain('a-rate', true),
            renderClampedGain('k-rate', true),
            renderClampedGain('a-rate', false)
        ]).then(function(res) {
            window.__r11.gainClamp = res.join('|');
        });

        // 3. Built-in oscillator waveform normalization (4096-pt peak === 1.0,
        //    consistent fixed scale across direct-Fourier and wavetable paths).
        function oscPeak(type, freq, sr, len) {
            var c = new OfflineAudioContext(1, len, sr);
            var o = c.createOscillator();
            o.type = type;
            o.frequency.value = freq;
            o.connect(c.destination);
            o.start(0);
            return c.startRendering().then(function(out) {
                var d = out.getChannelData(0);
                var peak = 0;
                for (var i = 0; i < d.length; i++) peak = Math.max(peak, Math.abs(d[i]));
                return peak;
            });
        }
        Promise.all([
            oscPeak('square', 48000 / 4096, 48000, 4096),
            oscPeak('sawtooth', 48000 / 4096, 48000, 4096),
            oscPeak('triangle', 48000 / 4096, 48000, 4096),
            oscPeak('square', 48000 / 129, 48000, 512),
            oscPeak('square', 48000 / 131, 48000, 512)
        ]).then(function(p) {
            window.__r11.oscNorm = [
                Math.abs(p[0] - 1.0) < 1e-4,
                Math.abs(p[1] - 1.0) < 1e-4,
                Math.abs(p[2] - 1.0) < 1e-4,
                Math.abs(p[3] - p[4]) < 0.02
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__r11.loopClamp"), "1,2,1,2,1,2");
    assert_eq!(eval(&mut rt, "window.__r11.gainClamp"), "true|true|true");
    assert_eq!(eval(&mut rt, "window.__r11.oscNorm"), "true|true|true|true");
}

#[test]
fn offline_audio_null_buffer_clears_acquired_and_zero_tau_target_at_start() {
    let mut rt = page("https://audio.example/r12");
    eval(
        &mut rt,
        r#"
        window.__r12 = {};

        // 1. Setting buffer = null after start() clears the acquired snapshot and renders silence;
        //    re-assigning a non-null buffer afterwards still throws InvalidStateError.
        var cNull = new OfflineAudioContext(1, 32, 3000);
        var b1 = cNull.createBuffer(1, 32, 3000);
        b1.getChannelData(0).fill(0.75);
        var b2 = cNull.createBuffer(1, 32, 3000);
        b2.getChannelData(0).fill(0.25);
        var sNull = cNull.createBufferSource();
        sNull.buffer = b1;
        sNull.connect(cNull.destination);
        sNull.start(0);
        sNull.buffer = null;
        var reassignErr = 'none';
        try { sNull.buffer = b2; } catch (e) { reassignErr = e.name; }
        cNull.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            var peak = 0;
            for (var i = 0; i < d.length; i++) peak = Math.max(peak, Math.abs(d[i]));
            window.__r12.nullBuf = [sNull.buffer === null, peak === 0, reassignErr].join('|');
        });

        // 2. setTargetAtTime(target, startTime, 0) applies target immediately at startTime
        //    for both k-rate playbackRate and a-rate GainNode.gain.
        var cTau = new OfflineAudioContext(1, 256, 3000);
        var rampBuf = cTau.createBuffer(1, 256, 3000);
        var rampCh = rampBuf.getChannelData(0);
        for (var i = 0; i < 256; i++) rampCh[i] = i;
        var sTau = cTau.createBufferSource();
        sTau.buffer = rampBuf;
        sTau.playbackRate.setTargetAtTime(0, 0, 0);
        sTau.connect(cTau.destination);
        sTau.start(0);
        cTau.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            window.__r12.zeroTauKRate = [d[0], d[64], d[128], d[255]].join(',');
        });

        var cGain = new OfflineAudioContext(1, 8, 3000);
        var oneBuf = cGain.createBuffer(1, 8, 3000);
        oneBuf.getChannelData(0).fill(1.0);
        var sGain = cGain.createBufferSource();
        sGain.buffer = oneBuf;
        var g = cGain.createGain();
        g.gain.setValueAtTime(1.0, 0);
        g.gain.setTargetAtTime(0.25, 2 / 3000, 0);
        sGain.connect(g);
        g.connect(cGain.destination);
        sGain.start(0);
        cGain.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            window.__r12.zeroTauARate = [d[0], d[1], d[2], d[3]].join(',');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__r12.nullBuf"), "true|true|InvalidStateError");
    assert_eq!(eval(&mut rt, "window.__r12.zeroTauKRate"), "0,0,0,0");
    assert_eq!(eval(&mut rt, "window.__r12.zeroTauARate"), "1,1,0.25,0.25");
}

#[test]
fn offline_audio_disconnected_modulators_and_promise_before_complete_task() {
    let mut rt = page("https://audio.example/r13");
    eval(
        &mut rt,
        r#"
        window.__r13 = {};

        // 1. Disconnected BufferSource with a looping -1 modulator on playbackRate
        //    has effective rate 0 and must NOT fire `ended` during a 1s render, while
        //    a +1 modulator (effective rate 2) finishes a 0.5s buffer at 0.25s.
        function runModEnded(modVal) {
            var ctx = new OfflineAudioContext(1, 3000, 3000);
            var halfSec = ctx.createBuffer(1, 1500, 3000);
            halfSec.getChannelData(0).fill(0.5);
            var src = ctx.createBufferSource();
            src.buffer = halfSec;
            src.playbackRate.value = 1;

            var modBuf = ctx.createBuffer(1, 64, 3000);
            modBuf.getChannelData(0).fill(modVal);
            var modSrc = ctx.createBufferSource();
            modSrc.buffer = modBuf;
            modSrc.loop = true;
            modSrc.connect(src.playbackRate);
            modSrc.start(0);

            var endedAt = null;
            src.onended = function() { endedAt = ctx.currentTime; };
            src.start(0);
            return ctx.startRendering().then(function() { return endedAt; });
        }
        Promise.all([runModEnded(-1), runModEnded(1)]).then(function(res) {
            window.__r13.modEnded = [
                res[0] === null,
                res[1] !== null && Math.abs(res[1] - 0.25) < 1e-3
            ].join('|');
        });

        // 2. Promise resolves before `complete` task runs so `await startRendering();
        //    ctx.oncomplete = handler` still receives the `complete` event.
        window.__r13.seq = [];
        (async function() {
            var ctx = new OfflineAudioContext(1, 32, 3000);
            var buf = await ctx.startRendering();
            window.__r13.seq.push('awaited:' + (buf instanceof AudioBuffer));
            ctx.oncomplete = function(e) {
                window.__r13.seq.push('complete:' + (e.renderedBuffer === buf));
            };
        })();
        "#,
    );
    rt.drain_microtasks();
    // After microtasks only: promise continuation ran, `complete` task is pending.
    assert!(
        rt.has_fast_active_work(Duration::from_millis(50)),
        "pending OfflineAudioContext complete event must mark fast active work"
    );
    assert_eq!(eval(&mut rt, "window.__r13.seq.join('|')"), "awaited:true");
    rt.tick_timers_and_raf();
    assert_eq!(eval(&mut rt, "window.__r13.modEnded"), "true|true");
    assert_eq!(
        eval(&mut rt, "window.__r13.seq.join('|')"),
        "awaited:true|complete:true"
    );
}

#[test]
fn offline_audio_param_rejects_overlapping_value_curve_automation() {
    let mut rt = page("https://audio.example/r14");
    eval(
        &mut rt,
        r#"
        function errName(fn) {
            try { fn(); return 'ok'; } catch (e) { return e.name; }
        }
        var ctx = new OfflineAudioContext(1, 3000, 3000);

        // 1. Existing curve [0, 1) rejects `.value` assignment at currentTime=0,
        //    events inside [0, 1), and overlapping curves, while allowing events/curves at 1.0.
        var g1 = ctx.createGain();
        g1.gain.setValueCurveAtTime([0, 1], 0, 1);
        window.__r14a = [
            errName(() => { g1.gain.value = 0.5; }),
            g1.gain.value === 0 ? 'kept0' : 'mutated',
            errName(() => g1.gain.setValueAtTime(0, 0)),
            errName(() => g1.gain.setValueAtTime(0, 0.5)),
            errName(() => g1.gain.linearRampToValueAtTime(0.5, 0.5)),
            errName(() => g1.gain.exponentialRampToValueAtTime(0.5, 0.5)),
            errName(() => g1.gain.setTargetAtTime(0.5, 0.5, 0.1)),
            errName(() => g1.gain.setValueCurveAtTime([1, 0], 0, 0.5)),
            errName(() => g1.gain.setValueCurveAtTime([1, 0], 0.5, 1)),
            errName(() => g1.gain.setValueAtTime(0.25, 1.0)),
            errName(() => g1.gain.setValueCurveAtTime([0.25, 0.75], 1.0, 0.5))
        ].join('|');

        // 2. Inserting a curve over existing events inside (start, end) throws NotSupportedError,
        //    while an event exactly at start or end is allowed.
        var g2 = ctx.createGain();
        g2.gain.setValueAtTime(0.5, 0.5);
        window.__r14b = [
            errName(() => g2.gain.setValueCurveAtTime([0, 1], 0, 1)),
            errName(() => g2.gain.setValueCurveAtTime([0, 1], 0.5, 0.5)),
            errName(() => g2.gain.setValueCurveAtTime([0, 1], 0, 0.5))
        ].join('|');

        // 3. After cancelAndHoldAtTime(0.5) truncates [0, 1) -> [0, 0.5), events inside [0, 0.5)
        //    still throw NotSupportedError, while events at >= 0.5 succeed; after cancelScheduledValues(0),
        //    `.value` assignment succeeds too.
        var g3 = ctx.createGain();
        g3.gain.setValueCurveAtTime([0, 1], 0, 1);
        g3.gain.cancelAndHoldAtTime(0.5);
        var valBeforeCancel = errName(() => { g3.gain.value = 0.75; });
        g3.gain.cancelScheduledValues(0);
        var valAfterCancel = errName(() => { g3.gain.value = 0.75; });
        window.__r14c = [
            valBeforeCancel,
            valAfterCancel,
            g3.gain.value === 0.75 ? 'set075' : 'wrong'
        ].join('|');
        var g4 = ctx.createGain();
        g4.gain.setValueCurveAtTime([0, 1], 0, 1);
        g4.gain.cancelAndHoldAtTime(0.5);
        window.__r14d = [
            errName(() => g4.gain.setValueAtTime(0, 0.25)),
            errName(() => g4.gain.setValueAtTime(0.2, 0.5)),
            errName(() => g4.gain.linearRampToValueAtTime(0.8, 0.75))
        ].join('|');
        "#,
    );
    assert_eq!(
        eval(&mut rt, "window.__r14a"),
        "NotSupportedError|kept0|NotSupportedError|NotSupportedError|NotSupportedError|NotSupportedError|NotSupportedError|NotSupportedError|NotSupportedError|ok|ok"
    );
    assert_eq!(
        eval(&mut rt, "window.__r14b"),
        "NotSupportedError|ok|ok"
    );
    assert_eq!(
        eval(&mut rt, "window.__r14c"),
        "NotSupportedError|ok|set075"
    );
    assert_eq!(
        eval(&mut rt, "window.__r14d"),
        "NotSupportedError|ok|ok"
    );
}

#[test]
fn offline_audio_reverse_loop_past_end_stop_before_start_and_compressor_makeup() {
    let mut rt = page("https://audio.example/r15");
    eval(
        &mut rt,
        r#"
        window.__r15 = {};
        function errName(fn) {
            try { fn(); return 'ok'; } catch (e) { return e.name; }
        }

        // 1. Reverse looping source starting past loopEnd plays backward into the loop.
        var cRev = new OfflineAudioContext(1, 8, 3000);
        var revBuf = cRev.createBuffer(1, 5, 3000);
        revBuf.getChannelData(0).set([9, 1, 2, 7, 8]);
        var revSrc = cRev.createBufferSource();
        revSrc.buffer = revBuf;
        revSrc.loop = true;
        revSrc.loopStart = 1 / 3000;
        revSrc.loopEnd = 3 / 3000;
        revSrc.playbackRate.value = -1;
        revSrc.connect(cRev.destination);
        revSrc.start(0, 4 / 3000);
        cRev.startRendering().then(function(out) {
            window.__r15.revPastEnd = Array.from(out.getChannelData(0)).map(x => Math.round(x)).join(',');
        });

        // 2. Calling stop() before start() throws InvalidStateError without mutating stop_time.
        var cStop = new OfflineAudioContext(1, 32, 3000);
        var bStop = cStop.createBuffer(1, 32, 3000);
        bStop.getChannelData(0).fill(0.5);
        var sStop = cStop.createBufferSource();
        sStop.buffer = bStop;
        var oStop = cStop.createOscillator();
        oStop.frequency.value = 300;
        var stopErrs = [
            errName(() => sStop.stop()),
            errName(() => oStop.stop()),
            errName(() => sStop.stop(-1))
        ];
        sStop.connect(cStop.destination);
        sStop.start(0);
        oStop.start(0);
        stopErrs.push(errName(() => oStop.stop(0.005)));
        cStop.startRendering().then(function(out) {
            var d = out.getChannelData(0);
            window.__r15.stopCheck = stopErrs.concat([Math.abs(d[0] - 0.5) < 1e-5, Math.abs(d[31] - 0.5) < 1e-5]).join('|');
        });

        // 3. DynamicsCompressorNode applies automatic W3C makeup gain:
        //    threshold=-20 dB, knee=0, ratio=2 => fullRangeGain=-10 dB => makeup=+6 dB (~1.99526x).
        var cComp = new OfflineAudioContext(1, 128, 3000);
        var lowBuf = cComp.createBuffer(1, 128, 3000);
        lowBuf.getChannelData(0).fill(0.01);
        var lowSrc = cComp.createBufferSource();
        lowSrc.buffer = lowBuf;
        var comp = cComp.createDynamicsCompressor();
        comp.threshold.value = -20;
        comp.knee.value = 0;
        comp.ratio.value = 2;
        lowSrc.connect(comp).connect(cComp.destination);
        lowSrc.start(0);
        cComp.startRendering().then(function(out) {
            var settled = out.getChannelData(0)[100];
            var expected = 0.01 * Math.pow(10, 6 / 20);
            window.__r15.makeup = [
                settled > 0.015,
                Math.abs(settled - expected) < 1e-4,
                Math.abs(comp.reduction) < 1e-3
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(eval(&mut rt, "window.__r15.revPastEnd"), "8,7,2,1,2,1,2,1");
    assert_eq!(
        eval(&mut rt, "window.__r15.stopCheck"),
        "InvalidStateError|InvalidStateError|RangeError|ok|true|true"
    );
    assert_eq!(eval(&mut rt, "window.__r15.makeup"), "true|true|true");
}

#[test]
fn offline_audio_non_loop_reverse_playback_from_buffer_end() {
    let mut rt = page("https://audio.example/r16");
    eval(
        &mut rt,
        r#"
        window.__r16 = {};
        function runNonLoop(rate, offsetSamples, connected) {
            var ctx = new OfflineAudioContext(1, 8, 3000);
            var buf = ctx.createBuffer(1, 4, 3000);
            buf.getChannelData(0).set([1, 2, 3, 4]);
            var src = ctx.createBufferSource();
            src.buffer = buf;
            src.playbackRate.value = rate;
            if (connected) src.connect(ctx.destination);
            var endedAt = null;
            src.onended = function() { endedAt = Math.round(ctx.currentTime * 3000); };
            src.start(0, offsetSamples / 3000);
            return ctx.startRendering().then(function(out) {
                var samples = Array.from(out.getChannelData(0)).map(x => Math.round(x)).join(',');
                return samples + '@' + endedAt;
            });
        }
        Promise.all([
            runNonLoop(-1, 4, true),
            runNonLoop(-1, 10, true),
            runNonLoop(-1, 4, false),
            runNonLoop(1, 4, true)
        ]).then(function(res) {
            window.__r16.res = res.join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__r16.res"),
        "0,4,3,2,1,0,0,0@5|0,4,3,2,1,0,0,0@5|0,0,0,0,0,0,0,0@5|0,0,0,0,0,0,0,0@0"
    );
}

#[test]
fn offline_audio_fractional_loop_start_interpolation() {
    let mut rt = page("https://audio.example/r17");
    eval(
        &mut rt,
        r#"
        window.__r17 = {};
        var ctx = new OfflineAudioContext(1, 6, 3000);
        var buf = ctx.createBuffer(1, 4, 3000);
        buf.getChannelData(0).set([0, 0, 1, 0]);
        var src = ctx.createBufferSource();
        src.buffer = buf;
        src.loop = true;
        src.loopStart = 1.5 / 3000;
        src.loopEnd = 3 / 3000;
        src.playbackRate.value = 0.5;
        src.connect(ctx.destination);
        src.start(0, 1.5 / 3000);
        ctx.startRendering().then(function(out) {
            window.__r17.samples = Array.from(out.getChannelData(0))
                .map(x => Math.round(x * 100) / 100)
                .join(',');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__r17.samples"),
        "0.5,1,0.75,0.5,1,0.75"
    );
}

#[test]
fn offline_audio_compressor_knee_starts_at_threshold_and_joins_continuously() {
    let mut rt = page("https://audio.example/r18");
    eval(
        &mut rt,
        r#"
        window.__r18 = {};
        function probeCompressor(levelDb, threshold, knee, ratio) {
            var ctx = new OfflineAudioContext(1, 256, 3000);
            var amp = Math.pow(10, levelDb / 20);
            var buf = ctx.createBuffer(1, 256, 3000);
            buf.getChannelData(0).fill(amp);
            var src = ctx.createBufferSource();
            src.buffer = buf;
            var comp = ctx.createDynamicsCompressor();
            comp.threshold.value = threshold;
            comp.knee.value = knee;
            comp.ratio.value = ratio;
            comp.attack.value = 0;
            comp.release.value = 0;
            src.connect(comp).connect(ctx.destination);
            src.start(0);
            return ctx.startRendering().then(function(out) {
                return {
                    reduction: comp.reduction,
                    settled: out.getChannelData(0)[200]
                };
            });
        }
        // threshold=-20 dB, knee=20 dB, ratio=2 => knee spans [-20, 0] dB:
        // - at -25 dB (below threshold): reduction must be exact 0 dB (identity mapping).
        // - at -10 dB (knee midpoint):   reduction = -0.5 * 10^2 / 40 = -1.25 dB.
        // - at   0 dB (knee end = th+k): reduction = -0.5 * 20^2 / 40 = -5.0 dB,
        //   so fullRangeGain = -5 dB => automatic makeup = +3.0 dB.
        // - with threshold=-30, knee=20, ratio=2 at 0 dB (above knee end -10 dB):
        //   reduction = -0.5 * (0 - (-30) - 10) = -10.0 dB (continuous with -5 dB at -10 dB).
        Promise.all([
            probeCompressor(-25, -20, 20, 2),
            probeCompressor(-10, -20, 20, 2),
            probeCompressor(0, -20, 20, 2),
            probeCompressor(-10, -30, 20, 2),
            probeCompressor(0, -30, 20, 2)
        ]).then(function(r) {
            var expectedBelowOut = Math.pow(10, (-25 + 3.0) / 20);
            window.__r18.res = [
                Math.abs(r[0].reduction) < 1e-6,
                Math.abs(r[0].settled - expectedBelowOut) < 1e-4,
                Math.abs(r[1].reduction - (-1.25)) < 1e-4,
                Math.abs(r[2].reduction - (-5.0)) < 1e-4,
                Math.abs(r[3].reduction - (-5.0)) < 1e-4,
                Math.abs(r[4].reduction - (-10.0)) < 1e-4
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__r18.res"),
        "true|true|true|true|true|true"
    );
}

#[test]
fn offline_audio_loop_bounds_reset_when_loop_end_unset_or_invalid() {
    let mut rt = page("https://audio.example/r19");
    eval(
        &mut rt,
        r#"
        window.__r19 = {};
        function runLoop(loopStartSamples, loopEndSamples) {
            var ctx = new OfflineAudioContext(1, 6, 3000);
            var buf = ctx.createBuffer(1, 4, 3000);
            buf.getChannelData(0).set([1, 2, 3, 4]);
            var src = ctx.createBufferSource();
            src.buffer = buf;
            src.loop = true;
            src.loopStart = loopStartSamples / 3000;
            src.loopEnd = loopEndSamples / 3000;
            src.connect(ctx.destination);
            src.start(0);
            return ctx.startRendering().then(function(out) {
                return Array.from(out.getChannelData(0)).map(x => Math.round(x)).join(',');
            });
        }
        // Per W3C `#playback-AudioBufferSourceNode`:
        // - loopStart=2, loopEnd=0 (unset) => full buffer [1,2,3,4,1,2]
        // - loopStart=-1, loopEnd=2 (negative start) => full buffer [1,2,3,4,1,2]
        // - loopStart=3, loopEnd=1 (inverted) => full buffer [1,2,3,4,1,2]
        // - loopStart=0, loopEnd=2 (valid) => [1,2,1,2,1,2]
        // - loopStart=1, loopEnd=10 (clamped to buffer.duration) => [1,2,3,4,2,3]
        Promise.all([
            runLoop(2, 0),
            runLoop(-1, 2),
            runLoop(3, 1),
            runLoop(0, 2),
            runLoop(1, 10)
        ]).then(function(res) {
            window.__r19.res = res.join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__r19.res"),
        "1,2,3,4,1,2|1,2,3,4,1,2|1,2,3,4,1,2|1,2,1,2,1,2|1,2,3,4,2,3"
    );
}

#[test]
fn offline_audio_cancel_and_hold_equal_time_and_statechange_events() {
    let mut rt = page("https://audio.example/r21");
    eval(
        &mut rt,
        r#"
        window.__r21 = {};
        function renderGain(setup) {
            var ctx = new OfflineAudioContext(1, 3000, 3000);
            var buf = ctx.createBuffer(1, 3000, 3000);
            buf.getChannelData(0).fill(1.0);
            var src = ctx.createBufferSource();
            src.buffer = buf;
            var g = ctx.createGain();
            setup(g.gain);
            src.connect(g).connect(ctx.destination);
            src.start(0);
            return ctx.startRendering().then(function(out) {
                var d = out.getChannelData(0);
                // Probe t=0.25s (750), t=0.5s (1500), t=0.75s (2250), t=0.9s (2700)
                return [d[750], d[1500], d[2250], d[2700]]
                    .map(x => Math.round(x * 100) / 100)
                    .join(',');
            });
        }

        // 1. cancelAndHoldAtTime(0.5) preserves equal-time events and cancels only > 0.5:
        //  a) setValueAtTime(2, 0.5) + cancelAndHoldAtTime(0.5) => [1, 2, 2, 2]
        //  b) setValueAtTime(2, 0.5) + setValueAtTime(9, 0.8) + cancelAndHoldAtTime(0.5) => [1, 2, 2, 2]
        //  c) setTargetAtTime(5, 0.5, 0.1) + cancelAndHoldAtTime(0.5) => holds 1 (does not decay)
        //  d) setTargetAtTime(5, 0.5, 0) + cancelAndHoldAtTime(0.5) => instant jump to 5, held
        //  e) setValueCurveAtTime([2, 6], 0.5, 0.5) + cancelAndHoldAtTime(0.5) => holds 2
        //  f) setValueAtTime(2, 0.5) + linearRamp(6, 1.0) + cancelAndHoldAtTime(0.5) => holds 2
        Promise.all([
            renderGain(p => { p.value = 1; p.setValueAtTime(2, 0.5); p.cancelAndHoldAtTime(0.5); }),
            renderGain(p => { p.value = 1; p.setValueAtTime(2, 0.5); p.setValueAtTime(9, 0.8); p.cancelAndHoldAtTime(0.5); }),
            renderGain(p => { p.value = 1; p.setTargetAtTime(5, 0.5, 0.1); p.cancelAndHoldAtTime(0.5); }),
            renderGain(p => { p.value = 1; p.setTargetAtTime(5, 0.5, 0); p.cancelAndHoldAtTime(0.5); }),
            renderGain(p => { p.value = 1; p.setValueCurveAtTime([2, 6], 0.5, 0.5); p.cancelAndHoldAtTime(0.5); }),
            renderGain(p => { p.value = 1; p.setValueAtTime(2, 0.5); p.linearRampToValueAtTime(6, 1.0); p.cancelAndHoldAtTime(0.5); })
        ]).then(function(res) {
            window.__r21.cancelHold = res.join('|');
        });

        // 2. OfflineAudioContext fires `statechange` (`onstatechange` + listener) for
        //    `running` and `closed` transitions, in order, with `complete` afterwards.
        var off = new OfflineAudioContext(1, 64, 3000);
        var offLog = [];
        off.onstatechange = function(e) {
            offLog.push('on:' + off.state + ':' + (e instanceof Event) + ':' + e.type + ':' + e.isTrusted);
        };
        off.addEventListener('statechange', function(e) {
            offLog.push('el:' + off.state);
        });
        off.oncomplete = function() {
            offLog.push('complete:' + off.state);
        };
        var pOff = off.startRendering();
        window.__r21.syncAfterStart = off.state + '|' + offLog.length;
        pOff.then(function() {
            offLog.push('resolved:' + off.state);
        });

        // 3. Cross-realm iframe OfflineAudioContext dispatches `statechange` with child realm Event.
        var ifr = document.createElement('iframe');
        document.body.appendChild(ifr);
        var cw = ifr.contentWindow;
        var childOff = new cw.OfflineAudioContext(1, 32, 3000);
        var childStates = [];
        childOff.onstatechange = function(e) {
            childStates.push(childOff.state + ':' + (e instanceof cw.Event) + ':' + !(e instanceof Event));
        };
        childOff.startRendering();

        // 4. Realtime AudioContext resume/suspend/close queue `statechange` and reject post-close.
        var ac = new AudioContext();
        var acStates = [];
        ac.onstatechange = function() { acStates.push(ac.state); };
        ac.resume();
        window.__r21.acSync = ac.state + '|' + acStates.length;
        window.__r21.ac = ac;
        window.__r21.acStates = acStates;
        window.__r21.offLog = offLog;
        window.__r21.childStates = childStates;
        "#,
    );
    rt.drain_microtasks();
    rt.tick_timers_and_raf();

    assert_eq!(
        eval(&mut rt, "window.__r21.cancelHold"),
        "1,2,2,2|1,2,2,2|1,1,1,1|1,5,5,5|1,2,2,2|1,2,2,2"
    );
    assert_eq!(eval(&mut rt, "window.__r21.syncAfterStart"), "running|0");
    assert_eq!(
        eval(&mut rt, "window.__r21.offLog.join('|')"),
        "on:running:true:statechange:true|el:running|resolved:closed|on:closed:true:statechange:true|el:closed|complete:closed"
    );
    assert_eq!(
        eval(&mut rt, "window.__r21.childStates.join('|')"),
        "running:true:true|closed:true:true"
    );
    assert_eq!(eval(&mut rt, "window.__r21.acSync"), "running|0");
    assert_eq!(eval(&mut rt, "window.__r21.acStates.join(',')"), "running");

    // Step through suspend -> close -> redundant close + post-close resume/suspend rejections.
    eval(
        &mut rt,
        r#"
        window.__r21.ac.suspend();
        "#,
    );
    rt.tick_timers_and_raf();
    eval(
        &mut rt,
        r#"
        window.__r21.ac.close();
        "#,
    );
    rt.tick_timers_and_raf();
    eval(
        &mut rt,
        r#"
        window.__r21.postClose = [];
        window.__r21.ac.close().then(() => window.__r21.postClose.push('close2:ok'));
        window.__r21.ac.resume().then(
            () => window.__r21.postClose.push('resume:ok'),
            e => window.__r21.postClose.push('resume:' + e.name)
        );
        window.__r21.ac.suspend().then(
            () => window.__r21.postClose.push('suspend:ok'),
            e => window.__r21.postClose.push('suspend:' + e.name)
        );
        "#,
    );
    rt.drain_microtasks();
    rt.tick_timers_and_raf();
    assert_eq!(
        eval(&mut rt, "window.__r21.acStates.join(',')"),
        "running,suspended,closed"
    );
    assert_eq!(
        eval(&mut rt, "window.__r21.postClose.join('|')"),
        "close2:ok|resume:InvalidStateError|suspend:InvalidStateError"
    );
}

#[test]
fn offline_audio_node_constructors_and_options_render_graph() {
    let mut rt = page("https://audio.example/r23");
    eval(
        &mut rt,
        r#"
        window.__r23 = {};
        function errName(fn) {
            try { fn(); return 'ok'; } catch (e) { return e.name; }
        }

        // 1. Construct a full graph using public Web Audio node constructors & options:
        //    AudioBufferSourceNode -> GainNode(0.5) -> AnalyserNode -> BiquadFilterNode -> DynamicsCompressorNode -> destination
        var ctx = new OfflineAudioContext(1, 256, 3000);
        var buf = new AudioBuffer({ numberOfChannels: 1, length: 4, sampleRate: 3000 });
        buf.getChannelData(0).set([1, 1, 1, 1]);

        var src = new AudioBufferSourceNode(ctx, {
            buffer: buf,
            loop: true,
            loopStart: 0,
            loopEnd: 4 / 3000,
            playbackRate: 1,
            detune: 0
        });
        var gain = new GainNode(ctx, {
            gain: 0.5,
            channelCount: 1,
            channelCountMode: 'explicit',
            channelInterpretation: 'discrete'
        });
        var analyser = new AnalyserNode(ctx, {
            fftSize: 512,
            minDecibels: -90,
            maxDecibels: -10,
            smoothingTimeConstant: 0.5
        });
        var filter = new BiquadFilterNode(ctx, {
            type: 'lowpass',
            frequency: 1500,
            Q: 0.7,
            detune: 0,
            gain: 0
        });
        var comp = new DynamicsCompressorNode(ctx, {
            threshold: 0,
            knee: 0,
            ratio: 1,
            attack: 0,
            release: 0,
            channelCount: 1,
            channelCountMode: 'explicit'
        });
        src.connect(gain).connect(analyser).connect(filter).connect(comp).connect(ctx.destination);
        src.start(0);

        // Also test OscillatorNode constructor with waveform & frequency options.
        var ctxOsc = new OfflineAudioContext(1, 64, 3000);
        var osc = new OscillatorNode(ctxOsc, { type: 'square', frequency: 300, detune: 0 });
        var oscGain = new GainNode(ctxOsc, { gain: 0.25 });
        osc.connect(oscGain).connect(ctxOsc.destination);
        osc.start(0);

        // Cross-realm GainNode constructor uses child realm prototypes.
        var ifr = document.createElement('iframe');
        document.body.appendChild(ifr);
        var cw = ifr.contentWindow;
        var childCtx = new cw.OfflineAudioContext(1, 16, 3000);
        var childGain = new cw.GainNode(childCtx, { gain: 0.25 });

        window.__r23.props = [
            src instanceof AudioBufferSourceNode && src instanceof AudioNode,
            gain instanceof GainNode && gain.gain.value === 0.5 && gain.gain.defaultValue === 1,
            gain.channelCount === 1 && gain.channelCountMode === 'explicit' && gain.channelInterpretation === 'discrete',
            analyser instanceof AnalyserNode && analyser.fftSize === 512 && analyser.frequencyBinCount === 256,
            analyser.minDecibels === -90 && analyser.maxDecibels === -10 && analyser.smoothingTimeConstant === 0.5,
            filter instanceof BiquadFilterNode && filter.type === 'lowpass' && filter.frequency.value === 1500 && Math.abs(filter.Q.value - 0.7) < 1e-6,
            comp instanceof DynamicsCompressorNode && comp.threshold.value === 0 && comp.ratio.value === 1 && comp.channelCount === 1,
            osc instanceof OscillatorNode && osc.type === 'square' && osc.frequency.value === 300,
            GainNode.length === 1 && AnalyserNode.length === 1 && BiquadFilterNode.length === 1 && DynamicsCompressorNode.length === 1 && OscillatorNode.length === 1 && AudioBufferSourceNode.length === 1,
            (childGain instanceof cw.GainNode) && !(childGain instanceof GainNode) && (childGain.gain instanceof cw.AudioParam) && childGain.gain.value === 0.25
        ].join('|');

        // Validation & AudioDestinationNode remaining illegal
        var otherBuf = new AudioBuffer({ numberOfChannels: 1, length: 4, sampleRate: 3000 });
        window.__r23.errs = [
            errName(() => GainNode(ctx)),
            errName(() => new GainNode()),
            errName(() => new GainNode({})),
            errName(() => new GainNode(ctx, 123)),
            errName(() => new AudioDestinationNode(ctx)),
            errName(() => new GainNode(ctx, { gain: NaN })),
            errName(() => new GainNode(ctx, { channelCountMode: 'bogus' })),
            errName(() => new AnalyserNode(ctx, { fftSize: 100 })),
            errName(() => new AnalyserNode(ctx, { minDecibels: -20, maxDecibels: -30 })),
            errName(() => new AnalyserNode(ctx, { smoothingTimeConstant: 1.5 })),
            errName(() => new BiquadFilterNode(ctx, { type: 'invalid' })),
            errName(() => new DynamicsCompressorNode(ctx, { channelCount: 4 })),
            errName(() => new DynamicsCompressorNode(ctx, { channelCountMode: 'max' })),
            errName(() => new OscillatorNode(ctx, { type: 'custom' })),
            errName(() => new OscillatorNode(ctx, { type: 'invalid' })),
            errName(() => new AudioBufferSourceNode(ctx, { buffer: {} })),
            errName(() => { src.buffer = otherBuf; })
        ].join('|');

        Promise.all([ctx.startRendering(), ctxOsc.startRendering()]).then(function(outs) {
            var d0 = outs[0].getChannelData(0);
            var d1 = outs[1].getChannelData(0);
            var oscPeak = 0;
            for (var i = 0; i < d1.length; i++) oscPeak = Math.max(oscPeak, Math.abs(d1[i]));
            window.__r23.rendered = [
                Math.abs(d0[200] - 0.5) < 1e-4,
                oscPeak > 0.15 && oscPeak < 0.35
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();

    assert_eq!(
        eval(&mut rt, "window.__r23.props"),
        "true|true|true|true|true|true|true|true|true|true"
    );
    assert_eq!(
        eval(&mut rt, "window.__r23.errs"),
        "TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|IndexSizeError|IndexSizeError|IndexSizeError|TypeError|NotSupportedError|NotSupportedError|InvalidStateError|TypeError|TypeError|InvalidStateError"
    );
    assert_eq!(eval(&mut rt, "window.__r23.rendered"), "true|true");
}

#[test]
fn offline_audio_param_same_timestamp_interleaved_events() {
    let mut rt = page("https://audio.example/r26");
    eval(
        &mut rt,
        r#"
        window.__r26 = {};
        function probeTimeline(setup) {
            var ctx = new OfflineAudioContext(1, 6000, 3000);
            var buf = ctx.createBuffer(1, 6000, 3000);
            buf.getChannelData(0).fill(1.0);
            var src = ctx.createBufferSource();
            src.buffer = buf;
            var g = ctx.createGain();
            setup(g.gain);
            src.connect(g).connect(ctx.destination);
            src.start(0);
            return ctx.startRendering().then(function(out) {
                var d = out.getChannelData(0);
                // t=0.5s (1500), t=1.0s (3000), t=1.5s (4500)
                return [d[1500], d[3000], d[4500]]
                    .map(x => Math.round(x * 100) / 100)
                    .join(',');
            });
        }
        // 1. Interleaved setValueAtTime(0, 1) -> linearRamp(2, 1) -> setValueAtTime(3, 1):
        //    t=0.5 stays at intrinsic 1.0 (NOT ramped to 1.5!), t>=1.0 is 3.0.
        // 2. Interleaved linearRamp(2, 1) -> setValueAtTime(5, 1) -> linearRamp(3, 1) from (0, 0):
        //    t=0.5 ramps along first ramp to 1.0, t>=1.0 is 3.0.
        // 3. Same-time setTargetAtTime(10, 1, 0) -> setTargetAtTime(20, 1, 0.5) from 0:
        //    t=0.5 is 0, t=1.0 jumps to 10, t=1.5 approaches 20 from 10 (~16.32).
        Promise.all([
            probeTimeline(p => {
                p.setValueAtTime(0, 1);
                p.linearRampToValueAtTime(2, 1);
                p.setValueAtTime(3, 1);
            }),
            probeTimeline(p => {
                p.setValueAtTime(0, 0);
                p.linearRampToValueAtTime(2, 1);
                p.setValueAtTime(5, 1);
                p.linearRampToValueAtTime(3, 1);
            }),
            probeTimeline(p => {
                p.setValueAtTime(0, 0);
                p.setTargetAtTime(10, 1, 0);
                p.setTargetAtTime(20, 1, 0.5);
            })
        ]).then(function(res) {
            window.__r26.res = res.join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__r26.res"),
        "1,3,3|1,3,3|0,10,16.32"
    );
}

#[test]
fn offline_audio_biquad_gain_uses_w3c_nominal_range() {
    let mut rt = page("https://audio.example/r28");
    eval(
        &mut rt,
        r#"
        window.__r28 = {};
        function renderLowshelf(gainDb) {
            var ctx = new OfflineAudioContext(1, 512, 48000);
            var buf = ctx.createBuffer(1, 512, 48000);
            buf.getChannelData(0).fill(1.0);
            var src = ctx.createBufferSource();
            src.buffer = buf;
            var f = ctx.createBiquadFilter();
            f.type = 'lowshelf';
            f.frequency.value = 3000;
            f.gain.value = gainDb;
            src.connect(f).connect(ctx.destination);
            src.start(0);
            return ctx.startRendering().then(function(out) {
                return {
                    minV: f.gain.minValue,
                    maxV: f.gain.maxValue,
                    tail: out.getChannelData(0)[511]
                };
            });
        }
        // Extreme negative peaking gain (-20000 dB) and extreme negative/positive Q
        // (-10000 / +10000) on lowpass & highpass must all remain finite (zero NaN/Inf).
        function renderOscFilter(type, qVal) {
            var c = new OfflineAudioContext(1, 256, 48000);
            var osc = c.createOscillator();
            osc.frequency.value = 440;
            var flt = c.createBiquadFilter();
            flt.type = type;
            flt.frequency.value = 350;
            flt.Q.value = qVal;
            osc.connect(flt).connect(c.destination);
            osc.start(0);
            return c.startRendering().then(function(out) {
                var d = out.getChannelData(0);
                for (var i = 0; i < d.length; i++) {
                    if (!Number.isFinite(d[i])) return false;
                }
                return true;
            });
        }
        var ctxPeak = new OfflineAudioContext(1, 64, 48000);
        var bufP = ctxPeak.createBuffer(1, 64, 48000);
        bufP.getChannelData(0).fill(1.0);
        var srcP = ctxPeak.createBufferSource();
        srcP.buffer = bufP;
        var fP = ctxPeak.createBiquadFilter();
        fP.type = 'peaking';
        fP.frequency.value = 1000;
        fP.gain.value = -20000;
        srcP.connect(fP).connect(ctxPeak.destination);
        srcP.start(0);

        Promise.all([
            renderLowshelf(-60),
            renderLowshelf(60),
            ctxPeak.startRendering(),
            renderOscFilter('lowpass', -10000),
            renderOscFilter('highpass', -10000),
            renderOscFilter('lowpass', 10000),
            renderOscFilter('highpass', 10000)
        ]).then(function(res) {
            var rNeg = res[0], rPos = res[1], pOut = res[2].getChannelData(0);
            var peakAllFinite = true;
            for (var i = 0; i < pOut.length; i++) {
                if (!Number.isFinite(pOut[i])) peakAllFinite = false;
            }
            window.__r28.res = [
                rNeg.minV < -3.4e38,
                rNeg.maxV > 1541.2 && rNeg.maxV < 1541.3,
                Math.abs(rNeg.tail - 0.001) < 1e-4,
                Math.abs(rPos.tail - 1000.0) < 1.0,
                peakAllFinite,
                res[3], res[4], res[5], res[6]
            ].join('|');
        });
        "#,
    );
    rt.drain_microtasks();
    assert_eq!(
        eval(&mut rt, "window.__r28.res"),
        "true|true|true|true|true|true|true|true|true"
    );
}
