//! Optional upstream conformance vectors. Set FERRUM_WPT to the directory
//! of a Web Platform Tests checkout. These are offline, data-only tests,
//! exercising the same JS constructor and getters used by loaded pages.
use ferrum_html::parse_html;
use ferrum_js::{JsRuntime, JsVal};
use ferrum_net::{CspPolicy, HttpClient, Url};
use std::{fs, path::PathBuf};

fn corpus(path: &str) -> String {
    let root = std::env::var_os("FERRUM_WPT")
        .map(PathBuf::from)
        .unwrap_or_else(|| "target/qa-ferrum/standards".into());
    let file = root.join(path);
    fs::read_to_string(&file)
        .unwrap_or_else(|e| panic!("Set FERRUM_WPT to a WPT checkout: {file:?} {e}"))
}
fn evaluate(input: String, script: &str) {
    let mut rt = JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    rt.csp = Some(CspPolicy::parse("default-src 'none'"));
    rt.set_global("vectors", JsVal::str(input));
    let v = rt.eval_script(script).expect("corpus runner");
    let report = rt.val_to_string(&v);
    let mut lines = report.lines();
    let summary = lines.next().expect("no summary");
    println!("{summary}");
    let mut failures = 0;
    for line in lines {
        println!("{line}");
        failures += 1;
    }
    assert_eq!(failures, 0, "{summary}");
}

#[test]
#[ignore = "Requires web-platform-tests/wpt url/resources/urltestdata.json"]
fn url_vectors() {
    evaluate(
        corpus("url/resources/urltestdata.json"),
        r#"
        var records=JSON.parse(vectors),fail=[],count=0;
        var keys=['href','origin','protocol','username','password','host','hostname','port','pathname','search','hash'];
        for(var i=0;i<records.length;i++){
            var x=records[i];
            if(typeof x==='string')continue;
            count++;
            var v=null,error='';
            try{v=x.base===null?new URL(x.input):new URL(x.input,x.base);}
            catch(e){error=e.name;}
            if(x.failure){
                if(error!=='TypeError')fail.push(i+' accepted '+(v?v.href:error));
                continue;
            }
            if(!v){fail.push(i+' rejected '+error);continue;}
            for(var j=0;j<keys.length;j++){
                var key=keys[j];
                if(x[key]!==undefined && v[key]!==x[key]){
                    fail.push(i+' '+key+' '+JSON.stringify(v[key])+' expected '+JSON.stringify(x[key]));
                    break;
                }
            }
        }
        ['WPT URL '+(count-fail.length)+'/'+count].concat(fail).join('\n')
    "#,
    );
}

#[test]
#[ignore = "Requires web-platform-tests/wpt url/resources/IdnaTestV2.json"]
fn url_idna() {
    evaluate(
        corpus("url/resources/IdnaTestV2.json"),
        r#"
        var records=JSON.parse(vectors),fail=[],count=0;
        for(var i=0;i<records.length;i++){
            var x=records[i];
            if(typeof x==='string' || x.input==='')continue;
            count++;
            var v=null,error='';
            try{v=new URL('https://'+x.input+'/x');}
            catch(e){error=e.name;}
            if(x.output===null){
                if(error!=='TypeError')fail.push(i+' accepted '+(v?v.href:error));
                continue;
            }
            if(!v){fail.push(i+' rejected '+error);continue;}
            if(v.host!==x.output || v.hostname!==x.output || v.pathname!=='/x' || v.href!=='https://'+x.output+'/x'){
                fail.push(i+' mismatch '+JSON.stringify(v.href)+' expected '+JSON.stringify(x.output));
            }
        }
        ['WPT IDNA '+(count-fail.length)+'/'+count].concat(fail).join('\n')
    "#,
    );
}

#[test]
#[ignore = "Requires web-platform-tests/wpt url/resources/setters_tests.json"]
fn url_setters() {
    evaluate(
        corpus("url/resources/setters_tests.json"),
        r#"
        var fields=JSON.parse(vectors),fail=[],count=0;
        for(var attr of Object.keys(fields)){
            if(attr==='comment') continue;
            var records=fields[attr];
            for(var i=0;i<records.length;i++){
                var x=records[i];
                count++;
                try {
                    var url=new URL(x.href);
                    url[attr]=x.new_value;
                    for(var k of Object.keys(x.expected)){
                        if(url[k]!==x.expected[k]){
                            fail.push(attr+' '+i+' '+k+' '+JSON.stringify(url[k])+' expected '+JSON.stringify(x.expected[k]));
                            break;
                        }
                    }
                } catch(e) {fail.push(attr+' '+i+' '+e.name);}
            }
        }
        ['WPT Setters '+(count-fail.length)+'/'+count].concat(fail).join('\n')
    "#,
    );
}
