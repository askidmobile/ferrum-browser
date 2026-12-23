use super::*;

fn assert_pair(name: &str, src: &str, expected: &str, numeric: bool) -> (u64, u64, u64, u64) {
    let (native, ns) = eval_with_mode(src, false);
    let (portable, ps) = eval_with_mode(src, true);
    assert_eq!(native, expected, "{name}: native result");
    assert_eq!(portable, expected, "{name}: portable result");
    assert_eq!(ns, ps, "{name}: native/portable stats differ");
    if numeric {
        assert!(
            ns.0 > 0 && ns.2 > 0,
            "{name}: expected numeric bytecode, got {ns:?}"
        );
    } else {
        assert_eq!(
            ns.0, 0,
            "{name}: plan must refuse numeric bytecode, got {ns:?}"
        );
    }
    ns
}

fn assert_refused_equal(name: &str, src: &str) -> String {
    let (native, ns) = eval_with_mode(src, false);
    let (portable, ps) = eval_with_mode(src, true);
    assert_eq!(native, portable, "{name}: native/portable results differ");
    assert_eq!(ns, ps, "{name}: native/portable stats differ");
    assert_eq!(ns.0, 0, "{name}: plan must refuse numeric bytecode, got {ns:?}");
    native
}

const SETUP: &str = r#"
    function fresh(c){return c.live || c.next!==void 0}
    function touch(c,p){if(fresh(c)&&c.version!==p.version){c.value=p.value+1;c.version=p.version}return c.value}
    function link(c,p){return function(){return touch(c,p)}}
    var cells=[], work=[], source={value:0,version:0}, last=source;
    for(let i=0;i<128;i++){let c={live:true,version:-1,value:0};cells.push(c);work.push(link(c,last));last=c}
"#;

fn dependent_script(body: &str, tail: &str) -> String {
    format!(
        "{SETUP}\nfunction batch(){{let s=0;for(let j=0;j<512;j++){{{body}}}return s}}\nvar out=batch();\n{tail}"
    )
}

#[test]
fn dependent_reads_basic_and_repeated_activation_match_portable() {
    let src = dependent_script(
        "source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()",
        "out+':'+source.value+':'+source.version+':'+cells[0].value+':'+cells[127].value+':'+cells[0].version",
    );
    let stats = assert_pair(
        "dependent_reads_basic",
        &src,
        "20971520:511:512:512:639:512",
        true,
    );
    assert!(stats.2 >= 500, "expected outer plan iterations, got {stats:?}");

    let repeated = format!(
        "{SETUP}\nfunction batch(){{let s=0;for(let j=0;j<512;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nvar a=batch();var b=batch();\na+':'+b+':'+source.value+':'+source.version+':'+cells[0].value+':'+cells[127].value+':'+cells[0].version"
    );
    let stats = assert_pair(
        "dependent_reads_repeated",
        &repeated,
        "20971520:20971520:511:1024:512:639:1024",
        true,
    );
    assert!(stats.0 >= 2, "both activations should run bytecode: {stats:?}");
}

#[test]
fn dependent_reads_truthy_false_and_undefined_next() {
    let live_false = r#"
        function fresh(c){return c.live || c.next!==void 0}
        function touch(c,p){if(fresh(c)&&c.version!==p.version){c.value=p.value+1;c.version=p.version}return c.value}
        function link(c,p){return function(){return touch(c,p)}}
        var cells=[],work=[],source={value:0,version:0},last=source;
        for(let i=0;i<128;i++){let c={live:false,version:-1,value:0};cells.push(c);work.push(link(c,last));last=c}
        function batch(){let s=0;for(let j=0;j<512;j++){source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}return s}
        var out=batch();
        out+':'+source.value+':'+source.version+':'+cells[0].value+':'+cells[127].value+':'+cells[0].version
    "#;
    assert_pair("live_false", live_false, "0:511:512:0:0:-1", true);

    let next_undefined = live_false.replace(
        "{live:false,version:-1,value:0}",
        "{live:false,version:-1,value:0,next:undefined}",
    );
    assert_pair("next_undefined", &next_undefined, "0:511:512:0:0:-1", true);

    let next_present = live_false.replace(
        "{live:false,version:-1,value:0}",
        "{live:false,version:-1,value:0,next:5}",
    );
    // `next!==undefined` is true, so touch still updates every cell.
    assert_pair(
        "next_present_refused",
        &next_present,
        "20971520:511:512:512:639:512",
        false,
    );

    let eq_semantics = dependent_script(
        "source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()",
        "out",
    )
    .replace("c.live || c.next!==void 0", "c.live === true || c.live == true");
    assert_pair("bool_equality_truthy", &eq_semantics, "20971520", true);
}

#[test]
fn dependent_reads_zero_inner_iterations_and_alias() {
    let zero = r#"
        function fresh(c){return c.live || c.next!==void 0}
        function touch(c,p){if(fresh(c)&&c.version!==p.version){c.value=p.value+1;c.version=p.version}return c.value}
        function link(c,p){return function(){return touch(c,p)}}
        var cells=[],work=[],source={value:0,version:0},last=source;
        for(let i=0;i<8;i++){let c={live:true,version:-1,value:0};cells.push(c);work.push(link(c,last));last=c}
        function batch(){let s=0;for(let j=0;j<64;j++){source.value=j;source.version++;for(let i=0;i<0;i++)s+=work[i]()}return s}
        var out=batch();
        out+':'+source.value+':'+source.version+':'+cells[0].value+':'+cells[0].version
    "#;
    assert_pair("zero_inner", zero, "0:63:64:0:-1", true);

    let alias = r#"
        function fresh(c){return c.live || c.next!==void 0}
        function touch(c,p){if(fresh(c)&&c.version!==p.version){c.value=p.value+1;c.version=p.version}return c.value}
        function link(c,p){return function(){return touch(c,p)}}
        var cells=[],work=[],source={value:0,version:0};
        for(let i=0;i<16;i++){let c={live:true,version:-1,value:0};cells.push(c);work.push(link(c,c))}
        function batch(){let s=0;for(let j=0;j<64;j++){source.value=j;source.version++;for(let i=0;i<16;i++)s+=work[i]()}return s}
        var out=batch();
        out+':'+source.version+':'+cells[0].version+':'+cells[0].value
    "#;
    assert_pair("alias_p_eq_c", alias, "0:64:-1:0", true);
}

#[test]
fn dependent_reads_reject_unsupported_setup() {
    let cases: Vec<(&str, String)> = vec![
        (
            "extra_field_refused",
            dependent_script(
                "source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()",
                "out",
            )
            .replace(
                "let c={live:true,version:-1,value:0}",
                "let c={live:true,version:-1,value:0,extra:1}",
            ),
        ),
        (
            "cell_accessor_refused",
            format!(
                "{SETUP}\nObject.defineProperty(cells[5],'next',{{get(){{return undefined}},configurable:true}});\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
        (
            "nonnumeric_value_refused",
            dependent_script(
                "source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()",
                "out",
            )
            .replace(
                "let c={live:true,version:-1,value:0}",
                "let c={live:false,version:-1,value:i===5?'x':0}",
            ),
        ),
        (
            "hole_work_refused",
            format!(
                "{SETUP}\nwork.length=130;\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
        (
            "extra_prop_work_refused",
            format!(
                "{SETUP}\nwork.extra=1;\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
        (
            "bound_element_refused",
            format!(
                "{SETUP}\nwork[127]=work[127].bind(null);\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
        (
            "different_ast_refused",
            format!(
                "{SETUP}\nfunction link2(c,p){{return function(){{return touch(c,p)}}}}\nwork[3]=link2(cells[3],cells[2]);\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
        (
            "proxy_array_refused",
            format!(
                "{SETUP}\nwork=new Proxy(work,{{}});\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
        (
            "proxy_element_refused",
            format!(
                "{SETUP}\nwork[0]=new Proxy(work[0],{{}});\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
        (
            "with_refused",
            format!(
                "{SETUP}\nfunction batch(){{let s=0;with({{x:1}}){{for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}}}return s}}\nbatch()"
            ),
        ),
        (
            "eval_refused",
            format!(
                "{SETUP}\nfunction batch(){{eval('void 0');let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
            ),
        ),
    ];
    for (name, src) in cases {
        assert_refused_equal(name, &src);
    }

    let frozen = format!(
        "{SETUP}\nObject.freeze(cells[5]);\nfunction batch(){{let s=0;for(let j=0;j<64;j++){{source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}}return s}}\nbatch()"
    );
    assert_refused_equal("frozen_cell_refused", &frozen);
}

#[test]
fn dependent_reads_template_guards_revalidate_between_activations() {
    fn run_mutation(name: &str, mutation: &str, expected: Option<&str>) -> String {
        let setup = dependent_script(
            "source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()",
            "out",
        );
        let mut first = Vec::new();
        for force_portable in [false, true] {
            let _guard = ForcePortableGuard::set(force_portable);
            let mut rt = test_runtime();
            rt.reset_numeric_bytecode_stats();
            rt.eval_script(&setup).unwrap();
            let s1 = rt.numeric_bytecode_stats();
            assert!(s1.0 > 0, "{name}: first activation must run bytecode: {s1:?}");
            rt.reset_numeric_bytecode_stats();
            let src = format!("{mutation}; batch()");
            let val = rt.eval_script(&src).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let s2 = rt.numeric_bytecode_stats();
            assert_eq!(
                s2.0, 0,
                "{name}: template guard must refuse changed activation: {s2:?}"
            );
            let text = rt.val_to_string(&val);
            if let Some(expected) = expected {
                assert_eq!(text, expected, "{name}: mutated result");
            }
            first.push(text);
        }
        assert_eq!(first[0], first[1], "{name}: native/portable result mismatch");
        first.remove(0)
    }

    run_mutation("mutation_add_field", "cells[3].extra=1", Some("20971520"));
    run_mutation("mutation_work_length", "work.push(work[0])", Some("20971520"));
    run_mutation(
        "mutation_reassign_touch",
        "touch=function(c,p){c.value=7;return c.value}",
        Some("458752"),
    );
    run_mutation("mutation_reassign_source", "source={value:0,version:0}", None);
    run_mutation(
        "mutation_reassign_work_element",
        "work[0]=link(cells[0],{value:0,version:0})",
        None,
    );
    run_mutation(
        "mutation_accessor_value",
        "Object.defineProperty(cells[0],'value',{get(){return 1},set(v){},configurable:true})",
        None,
    );
    run_mutation("mutation_delete_live", "delete cells[3].live", None);
}

#[test]
fn dependent_reads_plan_budget_and_interrupt_materialize_exactly() {
    let setup = format!("{SETUP}\nvar s=0,j=0;");
    let parsed = crate::parser::parse_script(
        "for(;j<500;j++){source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}",
    )
    .unwrap();
    let JsStmt::For(for_stmt) = &parsed[0] else {
        panic!("expected for loop");
    };
    let mut rt = test_runtime();
    rt.eval_script(&setup).unwrap();
    let this_val = JsVal::Object(rt.global_obj);
    let global_env = rt.global_env;
    let mut plan = Plan::compile(
        &mut rt,
        global_env,
        for_stmt.cond.as_ref().unwrap(),
        &for_stmt.body,
        for_stmt.step.as_ref(),
        &this_val,
    )
    .expect("dependent reads plan must compile");
    let mut bufs = Vec::new();
    let mut last = JsVal::Undefined;
    rt.step_budget = 100;
    rt.reset_numeric_bytecode_stats();
    let res = plan.try_run_bytecode(&mut rt, &mut bufs, &mut last, 1);
    assert_eq!(res, Some((false, false, 100)));
    plan.flush(&mut rt, &mut last);
    let state1 = rt
        .eval_script("[s,j,source.value,source.version,cells[0].value,cells[127].value,cells[0].version].join('|')")
        .unwrap();
    assert_eq!(rt.val_to_string(&state1), "1459200|100|99|100|100|227|100");

    rt.step_budget = 100_000;
    let res = plan.try_run_bytecode(&mut rt, &mut bufs, &mut last, 1);
    assert_eq!(res, Some((true, false, 400)));
    plan.flush(&mut rt, &mut last);
    let state2 = rt
        .eval_script("[s,j,source.value,source.version,cells[0].value,cells[127].value,cells[0].version].join('|')")
        .unwrap();
    assert_eq!(rt.val_to_string(&state2), "20096000|500|499|500|500|627|500");

    let mut states = Vec::new();
    for force_portable in [false, true] {
        let _guard = ForcePortableGuard::set(force_portable);
        let _cancel = CancelHookGuard;
        let mut rt = test_runtime();
        rt.eval_script(&setup).unwrap();
        let prog = crate::parser::parse_script(
            "for(;j<6000;j++){source.value=j;source.version++;for(let i=0;i<128;i++)s+=work[i]()}",
        )
        .unwrap();
        let interrupt = crate::Interrupt::default();
        let version = interrupt.version();
        CANCEL_AFTER_CHUNKS.with_borrow_mut(|h| *h = Some((interrupt.clone(), 1)));
        rt.reset_numeric_bytecode_stats();
        let err = interrupt
            .run(version, || rt.eval_parsed(&prog, 500_000))
            .expect_err("must abort on inter-chunk interrupt");
        let err_str = rt.val_to_string(&err);
        assert!(
            err_str.contains("AbortError: Script interrupted"),
            "unexpected error: {err_str}"
        );
        let stats = rt.numeric_bytecode_stats();
        assert_eq!(stats.0, 1, "{stats:?}");
        assert_eq!(stats.1, 1, "{stats:?}");
        assert_eq!(stats.2, 4096, "{stats:?}");
        let state = rt
            .eval_script("[s,j,source.value,source.version,cells[0].value,cells[127].value,cells[0].version].join('|')")
            .unwrap();
        let text = rt.val_to_string(&state);
        let outer = 4107u64;
        let s = outer * 8256 + 128 * (outer * (outer - 1) / 2);
        assert_eq!(
            text,
            format!(
                "{s}|{outer}|{}|{outer}|{outer}|{}|{outer}",
                outer - 1,
                outer + 127
            )
        );
        states.push((text, stats));
    }
    assert_eq!(states[0], states[1]);
}
