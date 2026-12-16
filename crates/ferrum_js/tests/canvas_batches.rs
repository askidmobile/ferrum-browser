//! Canvas snapshots as seen by the DOM, JavaScript pixel readers and WebGL.
use ferrum_html::parse_html;
use ferrum_js::{DomEventInit, JsRuntime, JsVal, dispatch_dom_event};
use ferrum_net::{HttpClient, Sha2, Url, base64};
use std::time::Instant;

fn runtime(markup: &str) -> JsRuntime {
    JsRuntime::new(
        parse_html(markup),
        Url::parse("https://canvas.example/").unwrap(),
        HttpClient::new(),
    )
}

fn run(rt: &mut JsRuntime, script: &str) -> String {
    let value = rt.eval_script(script).unwrap_or_else(|e| panic!("{e}"));
    rt.val_to_string(&value)
}

fn pixels<'a>(rt: &'a JsRuntime, name: &str) -> &'a [u8] {
    let id = rt.doc.get_element_by_id(name).unwrap();
    &rt.doc.canvas_surfaces[&id].rgba
}

fn assert_current(rt: &JsRuntime, name: &str) {
    let id = rt.doc.get_element_by_id(name).unwrap();
    let s = &rt.doc.canvas_surfaces[&id];
    let (width, height, actual) = if let Some(c) = rt.canvas2d_map.get(&id) {
        (c.surface.width, c.surface.height, &c.surface.data)
    } else {
        let gl = &rt.webgl_map[&id];
        (gl.width, gl.height, &gl.color_buffer)
    };
    assert_eq!((s.width, s.height), (width, height));
    if s.rgba.is_empty() {
        assert!(actual.iter().all(|&v| v == 0), "lost pixels in {name}");
    } else {
        assert!(s.rgba == *actual, "stale canvas surface in {name}");
    }
}

fn decode_png_url(url: &str) -> Vec<u8> {
    let png = base64::decode(url.strip_prefix("data:image/png;base64,").unwrap()).unwrap();
    ferrum_image::decode_image(&png).unwrap().data
}

#[test]
fn synchronous_reads_self_copy_scaling_and_reentrant_events() {
    let mut rt =
        runtime("<canvas id=a width=4 height=1></canvas><canvas id=b width=8 height=2></canvas>");
    let result = run(
        &mut rt,
        r##"
        var a=document.getElementById("a"), b=document.getElementById("b");
        var x=a.getContext("2d"), y=b.getContext("2d"), seen=[];
        var pixel=(ctx,n)=>ctx.getImageData(n,0,1,1).data.join(",");
        x.putImageData(new ImageData(new Uint8ClampedArray([255,0,0,255,0,255,0,255,0,0,255,255]),3),0,0);
        x.drawImage(a,0,0,3,1,1,0,3,1);
        seen.push(pixel(x,1),pixel(x,2),pixel(x,3));
        a.addEventListener("copy",()=>{
            y.imageSmoothingEnabled=false;
            y.save();y.scale(2,2);y.drawImage(a,0,0);y.restore();
            seen.push(pixel(y,5),pixel(y,7));
            x.fillStyle="#ff00ff";x.fillRect(0,0,1,1);
        });
        a.dispatchEvent(new Event("copy"));
        y.drawImage(a,0,0);
        seen.push(pixel(y,0));
        var png=b.toDataURL();
        x.clearRect(0,0,4,1);
        y.drawImage(a,{valueOf(){x.fillStyle="#ffffff";x.fillRect(0,0,1,1);return 0}},0);
        seen.push(pixel(y,0));
        seen.join("|")
        "##,
    );
    assert_eq!(
        result,
        "255,0,0,255|0,255,0,255|0,0,255,255|0,255,0,255|0,0,255,255|255,0,255,255|255,255,255,255"
    );
    assert_eq!(
        &decode_png_url(&run(&mut rt, "png"))[..4],
        [255, 0, 255, 255]
    );
    assert_current(&rt, "a");
    assert_current(&rt, "b");
    assert_eq!(&pixels(&rt, "b")[60..], [0, 0, 255, 255]);
}

#[test]
fn webgl_upload_draw_image_and_export_capture_pixels_at_the_time_of_the_call() {
    let mut rt =
        runtime("<canvas id=a width=2 height=1></canvas><canvas id=b width=2 height=1></canvas>");
    let export = run(
        &mut rt,
        r##"
        var a=document.getElementById("a"), b=document.getElementById("b");
        var x=a.getContext("2d"), g=b.getContext("webgl2");
        function upload(canvas){
            g.bindTexture(g.TEXTURE_2D,g.createTexture());
            g.texImage2D(g.TEXTURE_2D,0,g.RGBA,g.RGBA,g.UNSIGNED_BYTE,canvas);
        }
        x.fillStyle="#ff0000"; x.fillRect(0,0,2,1);upload(a);
        g.clearColor(0,1,0,1);g.clear(g.COLOR_BUFFER_BIT);upload(b);
        x.drawImage(b,0,0);
        g.clearColor(1,1,0,1);g.clear(g.COLOR_BUFFER_BIT);
        var png=b.toDataURL();
        g.clearColor(0,0,1,1);g.clear(g.COLOR_BUFFER_BIT);
        png
        "##,
    );
    assert_eq!(decode_png_url(&export), [255, 255, 0, 255].repeat(2));
    assert_eq!(pixels(&rt, "a"), [0, 255, 0, 255].repeat(2));
    assert_eq!(pixels(&rt, "b"), [0, 0, 255, 255].repeat(2));
    let gl = &rt.webgl_map[&rt.doc.get_element_by_id("b").unwrap()];
    for color in [[255, 0, 0, 255], [0, 255, 0, 255]] {
        assert!(gl.textures.values().any(|t| t.rgba == color.repeat(2)));
    }
    assert_current(&rt, "a");
    assert_current(&rt, "b");
}

#[test]
fn resetting_or_resizing_discards_all_preceding_pixels_including_same_size_writes() {
    let mut rt =
        runtime("<canvas id=a width=6 height=3></canvas><canvas id=b width=3 height=2></canvas>");
    let answer = run(
        &mut rt,
        r##"
        var a=document.getElementById("a"), b=document.getElementById("b");
        var x=a.getContext("2d"), g=b.getContext("webgl");
        x.fillStyle="#ff0000";x.fillRect(0,0,6,3);
        var clone=a.cloneNode(true), blank=clone.getContext("2d").getImageData(0,0,1,1).data[3];
        a.width=6;
        var first=x.getImageData(0,0,1,1).data[3];
        x.fillRect(0,0,2,2);x.reset();
        x.fillStyle="#00ff00";x.fillRect(0,0,1,1);
        a.setAttribute("height","1");
        x.fillStyle="#0000ff";x.fillRect(5,0,1,1);
        g.clearColor(1,0,0,1);g.clear(g.COLOR_BUFFER_BIT);b.width=3;
        [blank,first,x===a.getContext("2d"),g===b.getContext("webgl")].join("|")
        "##,
    );
    assert_eq!(answer, "0|0|true|true");
    assert_current(&rt, "a");
    assert_current(&rt, "b");
    assert_eq!(&pixels(&rt, "a")[..20], [0; 20]);
    assert_eq!(&pixels(&rt, "a")[20..], [0, 0, 255, 255]);
    assert!(pixels(&rt, "b").iter().all(|&v| v == 0));
    run(&mut rt, "x.fillRect(0,0,6,1);a.width=0");
    assert!(pixels(&rt, "a").is_empty());
    assert_eq!(run(&mut rt, "a.toDataURL()"), "data:,");
    run(&mut rt, "a.width=5;x.fillRect(0,0,5,1);x.reset()");
    assert!(pixels(&rt, "a").is_empty());
}

#[test]
fn taint_is_immediate_and_survives_a_clear_but_not_a_bitmap_reset() {
    let mut rt = runtime(
        "<canvas id=a width=1 height=1></canvas><canvas id=b width=1 height=1></canvas><canvas id=c></canvas>",
    );
    let a = rt.doc.get_element_by_id("a").unwrap();
    rt.doc.canvas_tainted.insert(a);
    let answer = run(
        &mut rt,
        r#"
        var a=document.getElementById("a"), b=document.getElementById("b");
        var x=a.getContext("2d"), y=b.getContext("2d"), g=document.getElementById("c").getContext("webgl");
        function check(fn){try{fn();return "ok"}catch(e){return e.name}}
        x.fillRect(0,0,1,1);
        y.drawImage(a,0,0);y.clearRect(0,0,1,1);
        var denied=[()=>y.getImageData(0,0,1,1),()=>b.toDataURL(),()=>b.toBlob(()=>{}),
          ()=>g.texImage2D(g.TEXTURE_2D,0,g.RGBA,g.RGBA,g.UNSIGNED_BYTE,b)].map(check);
        b.width=1;
        denied.push(check(()=>b.toDataURL()));
        denied.join("|")
        "#,
    );
    assert_eq!(
        answer,
        "SecurityError|SecurityError|SecurityError|SecurityError|ok"
    );
    assert_current(&rt, "b");
    assert!(rt.doc.canvas_tainted.contains(&a));
}

#[test]
fn host_events_ticks_exceptions_and_detached_canvases_publish_correctly() {
    let mut rt = runtime("<!doctype html><body><canvas id=a width=4 height=1></canvas>");
    run(
        &mut rt,
        "var a=document.getElementById('a'), x=a.getContext('2d');",
    );
    rt.canvas_dirty = false;
    rt.dom_mutated = false;
    run(
        &mut rt,
        "var d=document.createElement('canvas'); d.getContext('2d').fillRect(0,0,1,1)",
    );
    assert!(!rt.canvas_dirty);
    assert_eq!(
        run(&mut rt, "d.getContext('2d').getImageData(0,0,1,1).data[3]"),
        "255"
    );
    rt.dom_mutated = false;
    assert!(
        rt.eval_script("x.fillStyle='#ff0000'; x.fillRect(0,0,1,1);throw 'expected'")
            .is_err()
    );
    assert!(!rt.dom_mutated);
    assert!(std::mem::take(&mut rt.canvas_dirty));
    assert_current(&rt, "a");
    let frozen = rt.doc.clone();
    let id = rt.doc.get_element_by_id("a").unwrap();
    run(
        &mut rt,
        r##"
        a.addEventListener("click",()=>{
            x.fillStyle="#00ff00"; x.fillRect(1,0,1,1);
            Promise.resolve().then(()=>{x.fillStyle="#0000ff";x.fillRect(2,0,1,1)});
            requestAnimationFrame(()=>{x.fillStyle="#ffffff";x.fillRect(3,0,1,1)});
        })
        "##,
    );
    dispatch_dom_event(
        &mut rt,
        Some(id),
        DomEventInit {
            event_type: "click".into(),
            ..Default::default()
        },
    );
    assert_eq!(&pixels(&rt, "a")[4..12], [0, 255, 0, 255, 0, 0, 255, 255]);
    assert!(std::mem::take(&mut rt.canvas_dirty));
    rt.tick_timers_and_raf();
    assert_current(&rt, "a");
    assert_eq!(&pixels(&rt, "a")[12..16], [255; 4]);
    assert!(rt.canvas_dirty);
    assert_eq!(&frozen.canvas_surfaces[&id].rgba[4..16], [0; 12]);
    let JsVal::Object(cb) = rt.eval_script("()=>x.clearRect(0,0,4,1)").unwrap() else {
        panic!("callback expected")
    };
    rt.call_function(cb, JsVal::Undefined, &[]).unwrap();
    assert_eq!(pixels(&rt, "a"), [0; 16]);
}

const GL_SETUP: &str = r#"
    var gl=c.getContext('webgl');
    var vs=gl.createShader(gl.VERTEX_SHADER);
    gl.shaderSource(vs,'attribute vec2 a; void main(){gl_Position=vec4(a,0.0,1.0);}');
    gl.compileShader(vs);
    var fs=gl.createShader(gl.FRAGMENT_SHADER);
    gl.shaderSource(fs,'precision mediump float; void main(){gl_FragColor=vec4(0.0,1.0,0.0,1.0);}');
    gl.compileShader(fs);
    var prog=gl.createProgram();
    gl.attachShader(prog,vs);gl.attachShader(prog,fs);gl.linkProgram(prog);gl.useProgram(prog);
    gl.bindBuffer(gl.ARRAY_BUFFER,gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER,new Float32Array([-1,-1,3,-1,-1,3]),gl.STATIC_DRAW);
    var loc=gl.getAttribLocation(prog,'a');
    gl.enableVertexAttribArray(loc);gl.vertexAttribPointer(loc,2,gl.FLOAT,false,0,0);
"#;

#[test]
fn line_dash_conversion_normalization_and_state_are_visible_to_script() {
    let mut rt = runtime("<canvas id=a width=12 height=3></canvas>");
    let result = run(
        &mut rt,
        r#"
        var c=document.getElementById('a'), x=c.getContext('2d');
        var log=[x.getLineDash().length,x.lineDashOffset];
        x.setLineDash(new Float64Array([1,2,3]));
        x.lineDashOffset={ valueOf(){return -1.25} };
        var read=x.getLineDash();read[0]=100;
        x.save();x.setLineDash([9]);x.lineDashOffset=4;x.restore();
        x.setLineDash([-2,1]);x.setLineDash([NaN]);x.setLineDash([Infinity,1]);
        x.lineDashOffset=Infinity;
        log.push(x.getLineDash().join(','),x.lineDashOffset);
        var list=[3,2];x.setLineDash(list);list[0]=200;
        x.lineDashOffset='1';
        x.beginPath();x.moveTo(0,1.5);x.lineTo(12,1.5);x.stroke();
        log.push(x.getLineDash().join(','),x.lineDashOffset);
        try{x.setLineDash(null)}catch(e){log.push(e.name)}
        try{x.setLineDash([Symbol()])}catch(e){log.push(e.name)}
        log.join('|')
        "#,
    );
    assert_eq!(result, "0|0|1,2,3,1,2,3|-1.25|3,2|1|TypeError|TypeError");
    let row: Vec<_> = pixels(&rt, "a")[48..96]
        .chunks_exact(4)
        .map(|p| p[3])
        .collect();
    assert_eq!(row, [255, 255, 0, 0, 255, 255, 255, 0, 0, 255, 255, 255]);
    assert_eq!(
        run(
            &mut rt,
            "c.width=12;[x.getLineDash().length,x.lineDashOffset].join()"
        ),
        "0,0"
    );
    assert_eq!(
        run(
            &mut rt,
            "x.setLineDash([5,4]);x.lineDashOffset=3;x.reset();[x.getLineDash().length,x.lineDashOffset].join()"
        ),
        "0,0"
    );
}

#[test]
fn clipping_rules_ellipse_and_draw_image_are_composited_before_export() {
    let mut rt = runtime("<canvas id=a width=20 height=20></canvas>");
    let result = run(
        &mut rt,
        r##"
        var c=document.getElementById("a"),x=c.getContext("2d"),log=[];
        var tile=document.createElement("canvas");tile.width=1;tile.height=1;
        var s=tile.getContext("2d");s.fillStyle="#ff0000";s.fillRect(0,0,1,1);
        x.save();
        x.beginPath();x.rect(0,0,20,20);x.rect(8,8,4,4);x.clip("evenodd");
        x.beginPath();x.ellipse(10,10,7,3,Math.PI/2,0,Math.PI*2);x.clip();
        x.drawImage(tile,0,0,20,20);
        x.restore();
        x.fillStyle="#00ff00";x.fillRect(0,0,1,1);
        for (var p of [[0,0],[10,4],[10,10],[15,10]]) log.push(x.getImageData(p[0],p[1],1,1).data.join(","));
        try {x.ellipse(1,1,-1,1,0,0,2)} catch (e) {log.push(e.name)}
        try {x.clip("other")} catch (e) {log.push(e.name)}
        var encoded=c.toDataURL();
        log.join("|")
        "##,
    );
    assert_eq!(
        result,
        "0,255,0,255|255,0,0,255|0,0,0,0|0,0,0,0|IndexSizeError|TypeError"
    );
    assert_current(&rt, "a");
    assert_eq!(decode_png_url(&run(&mut rt, "encoded")), pixels(&rt, "a"));
}

#[test]
fn canvas_text_baseline_alignment_and_max_width_follow_the_saved_state() {
    let mut rt = runtime("<canvas id=c width=96 height=48></canvas>");
    let result = run(
        &mut rt,
        r#"
        var c=document.getElementById('c'), x=c.getContext('2d');
        x.font='18px Arial';x.textAlign='center';x.textBaseline='middle';
        x.save();x.textAlign='start';x.textBaseline='top';x.restore();
        x.textAlign='invalid';x.textBaseline='invalid';
        x.fillText('WWWWWW',48,24,24);
        [x.textAlign,x.textBaseline].join(',')
        "#,
    );
    assert_eq!(result, "center,middle");
    let mut limits = [96, 48, 0, 0];
    for (i, p) in pixels(&rt, "c").chunks_exact(4).enumerate() {
        if p[3] > 16 {
            let (x, y) = (i % 96, i / 96);
            limits = [
                limits[0].min(x),
                limits[1].min(y),
                limits[2].max(x),
                limits[3].max(y),
            ];
        }
    }
    assert!(limits[0] >= 34 && limits[0] < 48, "{limits:?}");
    assert!(limits[2] > 48 && limits[2] <= 62, "{limits:?}");
    assert!(limits[1] < 24 && limits[3] > 24, "{limits:?}");
    assert_eq!(
        run(
            &mut rt,
            "x.reset();x.fillText('W',0,20,0);[x.textAlign,x.textBaseline].join(',')"
        ),
        "start,alphabetic"
    );
    assert!(pixels(&rt, "c").iter().all(|&v| v == 0));
}

#[test]
fn webgl_to_blob_is_a_snapshot_even_if_canvas_is_immediately_resized() {
    let mut rt = runtime("<canvas id=a width=2 height=1></canvas>");
    run(
        &mut rt,
        r#"
        var c=document.getElementById("a"), gl=c.getContext("webgl"), urls=[];
        gl.clearColor(0,1,0,1);gl.clear(gl.COLOR_BUFFER_BIT);
        c.toBlob(b=>b.arrayBuffer().then(bytes=>urls.push(new Uint8Array(bytes).join(','))));
        c.width=1;
        gl.clearColor(1,0,0,1);gl.clear(gl.COLOR_BUFFER_BIT);
        "#,
    );
    let mut bytes = String::new();
    for _ in 0..10 {
        rt.tick_timers_and_raf();
        bytes = run(&mut rt, "urls.join('')");
        if !bytes.is_empty() {
            break;
        }
    }
    assert!(!bytes.is_empty());
    let png: Vec<_> = bytes.split(',').map(|v| v.parse::<u8>().unwrap()).collect();
    assert_eq!(
        ferrum_image::decode_image(&png).unwrap().data,
        [0, 255, 0, 255].repeat(2)
    );
    assert_eq!(pixels(&rt, "a"), [255, 0, 0, 255]);
}

#[test]
#[ignore = "Canvas throughput probe. Run with --ignored --nocapture --test-threads=1"]
fn canvas_batch_throughput() {
    let draw_rects = r#"
        x.clearRect(0,0,1024,768);
        for (var i=0;i<512;i++) x.fillRect((i*17)%1016,(i*7)%760,8,8);
    "#;
    for scenario in ["fillRect", "drawImage", "drawArrays", "raf", "event"] {
        let mut rt = runtime("<!doctype html><canvas id=c width=1024 height=768></canvas>");
        let id = rt.doc.get_element_by_id("c").unwrap();
        run(&mut rt, "var c=document.getElementById('c')");
        if scenario == "drawArrays" {
            run(&mut rt, GL_SETUP);
        } else {
            run(&mut rt, "var x=c.getContext('2d'); x.fillStyle='#00ff00';");
        }
        let code = match scenario {
            "drawImage" => {
                run(
                    &mut rt,
                    "var sprite=document.createElement('canvas');sprite.width=8;sprite.height=8;
                     var tile=sprite.getContext('2d');tile.fillStyle='#00ff00';tile.fillRect(0,0,8,8);",
                );
                "x.clearRect(0,0,1024,768);
                 for (var i=0;i<512;i++) x.drawImage(sprite,(i*17)%1016,(i*7)%760);"
            }
            "drawArrays" => {
                "gl.clear(gl.COLOR_BUFFER_BIT);
                 for(var i=0;i<512;i++){
                    gl.viewport((i*17)%1016,(i*7)%760,8,8);
                    gl.drawArrays(gl.TRIANGLES,0,3);
                 }"
            }
            "raf" | "event" => {
                run(
                    &mut rt,
                    &format!("function paint(){{{draw_rects}}} c.addEventListener('click',paint);"),
                );
                "requestAnimationFrame(paint)"
            }
            _ => draw_rects,
        };
        let mut times = Vec::new();
        for iteration in 0..6 {
            rt.canvas_dirty = false;
            let start = Instant::now();
            if scenario == "event" {
                dispatch_dom_event(
                    &mut rt,
                    Some(id),
                    DomEventInit {
                        event_type: "click".into(),
                        ..Default::default()
                    },
                );
            } else {
                rt.eval_script(code).unwrap();
                if scenario == "raf" {
                    rt.tick_timers_and_raf();
                }
            }
            let elapsed = start.elapsed();
            if iteration > 0 {
                times.push(elapsed);
            }
            assert!(rt.canvas_dirty, "{scenario}");
            assert_current(&rt, "c");
        }
        let rgba = pixels(&rt, "c");
        assert!(rgba.chunks_exact(4).any(|p| p == [0, 255, 0, 255]));
        let digest = Sha2::Sha256.hash(rgba);
        times.sort_unstable();
        println!(
            "{scenario}: 512 operations, 1024x768, median {:.3} ms, min {:.3} ms, sha256={:02x?}",
            times[2].as_secs_f64() * 1000.,
            times[0].as_secs_f64() * 1000.,
            digest,
        );
    }
}
