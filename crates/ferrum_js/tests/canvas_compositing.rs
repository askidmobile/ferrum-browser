//! `CanvasRenderingContext2D.globalCompositeOperation` parity checks.
//! Expected values were captured from Chromium for the same 1x1 blends and
//! source-in/copy clearing scenarios.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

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

#[test]
fn global_composite_operation_matches_chromium_porter_duff_results() {
    let mut rt = runtime("<canvas id=c width=1 height=1></canvas>");
    let out = run(
        &mut rt,
        r##"
        var c=document.getElementById('c'), x=c.getContext('2d');
        var ops=['source-over','source-in','source-out','source-atop',
                 'destination-over','destination-in','destination-out',
                 'destination-atop','lighter','copy','xor'];
        var out=[];
        for (var op of ops) {
            c.width=1; c.height=1;
            x=c.getContext('2d');
            x.fillStyle='rgb(255,0,0)'; x.fillRect(0,0,1,1);
            x.globalCompositeOperation=op;
            x.fillStyle='rgba(0,0,255,0.5)'; x.fillRect(0,0,1,1);
            out.push(op+'='+Array.from(x.getImageData(0,0,1,1).data).join(','));
        }
        out.join('|')
        "##,
    );
    assert_eq!(
        out,
        "source-over=127,0,128,255|source-in=0,0,255,128|source-out=0,0,0,0|\
         source-atop=127,0,128,255|destination-over=255,0,0,255|\
         destination-in=255,0,0,128|destination-out=255,0,0,127|\
         destination-atop=255,0,0,128|lighter=255,0,128,255|\
         copy=0,0,255,128|xor=255,0,0,127"
    );
}

#[test]
fn source_in_tints_icon_alpha_and_clears_uncovered_pixels() {
    let mut rt = runtime("<canvas id=c width=4 height=1></canvas>");
    let out = run(
        &mut rt,
        r##"
        var c=document.getElementById('c'), x=c.getContext('2d');
        var pixels=new Uint8ClampedArray([
            255,0,0,255,   0,255,0,128,   0,0,255,0,   255,255,0,64
        ]);
        x.putImageData(new ImageData(pixels,4,1),0,0);
        x.globalCompositeOperation='source-in';
        x.fillStyle='rgb(255,255,255)';
        x.fillRect(0,0,4,1);
        var d=x.getImageData(0,0,4,1).data;
        var masked=[]; for (var i=0;i<4;i++) masked.push(Array.from(d.slice(i*4,i*4+4)).join(','));
        // A smaller source-in shape also clears pixels outside the shape.
        c.width=4; c.height=1; x=c.getContext('2d');
        x.fillStyle='rgb(255,0,0)'; x.fillRect(0,0,4,1);
        x.globalCompositeOperation='source-in';
        x.fillStyle='rgb(0,255,0)'; x.fillRect(0,0,2,1);
        var e=x.getImageData(0,0,4,1).data, cleared=[];
        for (var i=0;i<4;i++) cleared.push(Array.from(e.slice(i*4,i*4+4)).join(','));
        masked.join('|')+' / '+cleared.join('|')
        "##,
    );
    assert_eq!(
        out,
        "255,255,255,255|255,255,255,128|0,0,0,0|255,255,255,64 / \
         0,255,0,255|0,255,0,255|0,0,0,0|0,0,0,0"
    );
}

#[test]
fn global_composite_operation_state_survives_save_restore_and_rejects_unknown() {
    let mut rt = runtime("<canvas id=c width=2 height=2></canvas>");
    let out = run(
        &mut rt,
        r##"
        var x=document.getElementById('c').getContext('2d');
        var log=[x.globalCompositeOperation];
        x.globalCompositeOperation='source-in'; log.push(x.globalCompositeOperation);
        x.save(); x.globalCompositeOperation='copy'; log.push(x.globalCompositeOperation);
        x.restore(); log.push(x.globalCompositeOperation);
        x.globalCompositeOperation='not-a-composite'; log.push(x.globalCompositeOperation);
        x.globalCompositeOperation='destination-over'; log.push(x.globalCompositeOperation);
        log.join('|')
        "##,
    );
    assert_eq!(
        out,
        "source-over|source-in|copy|source-in|source-in|destination-over"
    );
}

#[test]
fn draw_image_respects_composite_operation_and_clears_outside_copy() {
    let mut rt = runtime(
        "<canvas id=src width=2 height=2></canvas><canvas id=dst width=4 height=2></canvas>",
    );
    let out = run(
        &mut rt,
        r##"
        var s=document.getElementById('src'), sc=s.getContext('2d');
        sc.fillStyle='rgb(0,0,255)'; sc.fillRect(0,0,2,2);
        var d=document.getElementById('dst'), x=d.getContext('2d');
        x.fillStyle='rgb(255,0,0)'; x.fillRect(0,0,4,2);
        x.globalCompositeOperation='copy';
        x.drawImage(s,1,0);
        var data=x.getImageData(0,0,4,2).data, out=[];
        for (var i=0;i<8;i++) out.push(Array.from(data.slice(i*4,i*4+4)).join(','));
        out.join('|')
        "##,
    );
    assert_eq!(
        out,
        "0,0,0,0|0,0,255,255|0,0,255,255|0,0,0,0|\
         0,0,0,0|0,0,255,255|0,0,255,255|0,0,0,0"
    );
}
