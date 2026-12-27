//! Shared generator prototypes and request queue. While an asynchronous
//! generator is waiting, later requests stay in FIFO order in its traced
//! state. Advance a ready queue iteratively to avoid growing the Rust stack.
use super::*;
use iteration::result;
use std::collections::VecDeque;

#[derive(Clone)]
pub struct State {
    asynchronous: bool,
    running: bool,
    queue: VecDeque<(ObjId, Input)>,
}
impl State {
    pub(crate) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        for (promise, input) in &self.queue {
            mark(*promise);
            if let Input::Next(JsVal::Object(id))
            | Input::Throw(JsVal::Object(id))
            | Input::Return(JsVal::Object(id)) = input
            {
                mark(*id);
            }
        }
    }
}
const GENERATOR: &str = "%GeneratorPrototype%";
const ASYNC_GENERATOR: &str = "%AsyncGeneratorPrototype%";
const ASYNC_ITERATOR: &str = "%AsyncIteratorPrototype%";
const GENERATOR_FN: &str = "%GeneratorFunction.prototype%";
const ASYNC_FN: &str = "%AsyncFunction.prototype%";
const ASYNC_GENERATOR_FN: &str = "%AsyncGeneratorFunction.prototype%";

pub(in crate::vm) fn function_proto(rt: &JsRuntime, ast: &FunctionAst) -> ObjId {
    let name = match (ast.is_async, ast.is_generator) {
        (false, false) => return rt.function_proto,
        (true, true) => ASYNC_GENERATOR_FN,
        (true, false) => ASYNC_FN,
        (false, true) => GENERATOR_FN,
    };
    rt.dom_interfaces
        .get(name)
        .copied()
        .unwrap_or(rt.function_proto)
}
pub(in crate::vm) fn iterator_proto(rt: &JsRuntime, asynchronous: bool) -> ObjId {
    rt.dom_interfaces[if asynchronous {
        ASYNC_GENERATOR
    } else {
        GENERATOR
    }]
}
fn fixed(rt: &mut JsRuntime, obj: ObjId, key: &str, value: JsVal) {
    rt.set_hidden(obj, key, value);
    rt.heap[obj.0].props.get_mut(key).unwrap().writable = false;
}
pub(in crate::vm) fn install(rt: &mut JsRuntime, ordinary: ObjId) {
    let async_iterator = rt.alloc_plain_obj();
    rt.dom_interfaces
        .insert(ASYNC_ITERATOR.into(), async_iterator);
    rt.set_native_method(async_iterator, "@@asyncIterator", |_, this, _| Ok(this));
    if let JsVal::Object(f) = rt.heap[async_iterator.0].props["@@asyncIterator"].value {
        rt.name_function(f, "[Symbol.asyncIterator]", MethodKind::Method);
    }
    for (name, key, async_, generator, ctor_fn) in [
        (
            "GeneratorFunction",
            GENERATOR_FN,
            false,
            true,
            construct::<false, true> as NativeFn,
        ),
        (
            "AsyncGeneratorFunction",
            ASYNC_GENERATOR_FN,
            true,
            true,
            construct::<true, true> as NativeFn,
        ),
        (
            "AsyncFunction",
            ASYNC_FN,
            true,
            false,
            construct::<true, false> as NativeFn,
        ),
    ] {
        let proto = rt.alloc_obj(Some(rt.function_proto), ObjectKind::Ordinary);
        rt.dom_interfaces.insert(key.into(), proto);
        let ctor = rt.alloc_native_fn(name, ctor_fn);
        rt.heap[ctor.0].set_proto(Some(ordinary));
        rt.heap[ctor.0].constructible = true;
        rt.heap[ctor.0].native_length = 1;
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        rt.heap[ctor.0].props.get_mut("prototype").unwrap().writable = false;
        fixed(rt, proto, "constructor", JsVal::Object(ctor));
        fixed(rt, proto, "@@toStringTag", JsVal::str(name));
        if !generator {
            continue;
        }
        let parent = if async_ {
            async_iterator
        } else {
            rt.iterator_prototype()
        };
        let base = rt.alloc_obj(Some(parent), ObjectKind::Ordinary);
        rt.dom_interfaces.insert(
            if async_ { ASYNC_GENERATOR } else { GENERATOR }.into(),
            base,
        );
        fixed(rt, proto, "prototype", JsVal::Object(base));
        fixed(rt, base, "constructor", JsVal::Object(proto));
        fixed(
            rt,
            base,
            "@@toStringTag",
            JsVal::str(if async_ {
                "AsyncGenerator"
            } else {
                "Generator"
            }),
        );
        for (i, method) in ["next", "return", "throw"].into_iter().enumerate() {
            let f: NativeFn = match (async_, i) {
                (false, 0) => method_entry::<false, 0>,
                (false, 1) => method_entry::<false, 1>,
                (false, _) => method_entry::<false, 2>,
                (true, 0) => method_entry::<true, 0>,
                (true, 1) => method_entry::<true, 1>,
                (true, _) => method_entry::<true, 2>,
            };
            rt.set_native_method(base, method, f);
            if let JsVal::Object(f) = rt.heap[base.0].props[method].value {
                rt.heap[f.0].native_length = 1;
            }
        }
    }
}

fn construct<const ASYNC: bool, const GENERATOR: bool>(
    rt: &mut JsRuntime,
    _: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    dynamic(rt, args, ASYNC, GENERATOR)
}
pub(in crate::vm) fn dynamic(
    rt: &mut JsRuntime,
    args: &[JsVal],
    asynchronous: bool,
    generator: bool,
) -> Result<JsVal, JsVal> {
    dynamic_with_target(rt, args, asynchronous, generator, None)
}
pub(in crate::vm) fn dynamic_with_target(
    rt: &mut JsRuntime,
    args: &[JsVal],
    asynchronous: bool,
    generator: bool,
    target: Option<ObjId>,
) -> Result<JsVal, JsVal> {
    let mut all_trusted = !args.is_empty();
    let mut params = String::new();
    let mut body = String::new();
    for (index, value) in args.iter().enumerate() {
        let text = if let Some(text) = rt.trusted.get(value, crate::trusted::Type::Script) {
            text
        } else {
            all_trusted = false;
            strings::as_text(rt, value)?
        };
        if params.len().saturating_add(text.len()) > 16 * 1024 * 1024 {
            return Err(rt.throw_str("RangeError: function source too large"));
        }
        if index + 1 == args.len() {
            body.push_str(&text);
        } else {
            if index != 0 {
                params.push(',');
            }
            params.push_str(&text);
        }
    }
    rt.ident_cache.clear();
    let (source, close) = crate::parser::function_source(&params, &body, asynchronous, generator);
    if rt.csp.is_some() {
        crate::trusted::compile(
            rt,
            &JsString::from(source.as_str()),
            "Function",
            all_trusted,
        )?;
    }
    let caller_origin = rt.current_eval_origin_url();
    let ast_budget = rt.current_ast_budget();
    let ast = crate::parser::dynamic_function(
        &source,
        close,
        asynchronous,
        generator,
        Some(caller_origin.as_str()),
        ast_budget,
    )
    .map_err(|e| rt.throw_str(crate::parser::format_compile_error(&e).into_owned()))?;
    let fallback = function_proto(rt, &ast);
    let proto = match target {
        Some(t) => Some(rt.prototype_from_target(t, fallback)?),
        None => None,
    };
    let function = rt.instantiate_user_fn(Arc::new(ast), rt.global_env, None, None);
    if let JsVal::Object(id) = function {
        if let Some(p) = proto {
            rt.heap[id.0].set_proto(Some(p));
        }
        rt.name_function(id, "anonymous", MethodKind::Method);
    }
    Ok(function)
}

pub(super) fn create(
    rt: &mut JsRuntime,
    exec: Execution,
    func: Option<ObjId>,
) -> Result<JsVal, JsVal> {
    let asynchronous = exec.asynchronous;
    let proto = match func {
        Some(f) => match rt.get_prop(&JsVal::Object(f), "prototype")? {
            JsVal::Object(id) => id,
            _ => iterator_proto(rt, asynchronous),
        },
        None => iterator_proto(rt, asynchronous),
    };
    let object = rt.alloc_obj(
        Some(proto),
        ObjectKind::Generator(Box::new(State {
            running: false,
            asynchronous,
            queue: VecDeque::new(),
        })),
    );
    rt.continuations.insert(object, exec);
    Ok(JsVal::Object(object))
}
fn method_entry<const ASYNC: bool, const METHOD: u8>(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let v = args.first().cloned().unwrap_or(JsVal::Undefined);
    let input = match METHOD {
        0 => Input::Next(v),
        1 => Input::Return(v),
        _ => Input::Throw(v),
    };
    let JsVal::Object(owner) = this else {
        return invalid(rt, ASYNC);
    };
    let ObjectKind::Generator(state) = &rt.heap[owner.0].kind else {
        return invalid(rt, ASYNC);
    };
    if ASYNC != state.asynchronous {
        return invalid(rt, ASYNC);
    }
    let output = if ASYNC {
        rt.create_promise(PromiseState::Pending)
    } else {
        owner
    };
    let ObjectKind::Generator(state) = &mut rt.heap[owner.0].kind else {
        unreachable!()
    };
    if state.running {
        if ASYNC {
            if state.queue.len() >= 100_000 {
                let error = rt.throw_str("RangeError: too many outstanding generator requests");
                rt.settle_promise(output, error, true);
            } else {
                state.queue.push_back((output, input));
            }
            return Ok(JsVal::Object(output));
        }
        return Err(rt.throw_str("TypeError: generator is running"));
    }
    state.running = true;
    drive(rt, owner, output, input, true, false)
}
fn invalid(rt: &mut JsRuntime, asynchronous: bool) -> Result<JsVal, JsVal> {
    let e = rt.throw_str("TypeError: expected a compatible generator");
    if asynchronous {
        Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(e))))
    } else {
        Err(e)
    }
}

fn resume(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    if let (
        JsVal::Object(owner),
        [
            JsVal::Object(output),
            JsVal::Bool(reject),
            JsVal::Bool(returning),
            value,
            ..,
        ],
    ) = (this, args)
    {
        let input = if *reject {
            Input::Throw(value.clone())
        } else if *returning {
            Input::Return(value.clone())
        } else {
            Input::Next(value.clone())
        };
        drive(rt, owner, *output, input, false, false)?;
    }
    Ok(JsVal::Undefined)
}
fn wait(rt: &mut JsRuntime, owner: ObjId, output: ObjId, value: JsVal, returning: bool) {
    let promise = rt.resolved(value);
    wait_ready(rt,owner,output,promise,returning)
}
fn wait_ready(rt:&mut JsRuntime,owner:ObjId,output:ObjId,promise:ObjId,returning:bool){
    if let Some(exec) = rt.continuations.get_mut(&owner) {
        exec.waiting = Some(promise);
    }
    let target = rt.alloc_native_fn("", resume);
    let mut handler = |reject| {
        promise::closure(
            rt,
            target,
            owner,
            vec![
                JsVal::Object(output),
                JsVal::Bool(reject),
                JsVal::Bool(returning),
            ],
            1,
        )
    };
    let ok = handler(false);
    let fail = handler(true);
    rt.attach_reaction(promise, Some(ok), Some(fail), ReactionTarget::Ignore);
}
pub(super) fn drive(
    rt: &mut JsRuntime,
    owner: ObjId,
    first: ObjId,
    input: Input,
    request: bool,
    caller_has_frame: bool,
) -> Result<JsVal, JsVal> {
    let owner_realm = rt.heap[owner.0].realm;
    rt.with_realm(owner_realm, |rt| {
        drive_in_realm(rt, owner, first, input, request, caller_has_frame)
    })
}
fn drive_in_realm(
    rt: &mut JsRuntime,
    owner: ObjId,
    first: ObjId,
    mut input: Input,
    mut request: bool,
    mut caller_has_frame: bool,
) -> Result<JsVal, JsVal> {
    // Generators never enter the quick tier (`Coroutine`), but a compiled
    // caller can resume one through the native `next` glue. Attribute the
    // resumption's budget samples to the interpreted tier, overriding the
    // caller's bytecode tier for this scope.
    let _tier = crate::vm::quick::coverage::TierGuard::interpreted();
    let mut output = first;
    let mut budget = 100_000;
    loop {
        if request
            && !matches!(input, Input::Next(_))
            && rt
                .continuations
                .get(&owner)
                .is_some_and(|task| task.pc == 0)
        {
            // An unstarted generator has not entered any try/finally body.
            rt.continuations.remove(&owner);
        }
        if request
            && owner != output
            && let Input::Return(v) = input
        {
            wait(rt, owner, output, v, true);
            break;
        }
        let outcome = if let Some(mut exec) = rt.continuations.remove(&owner) {
            let skip_push = std::mem::replace(&mut caller_has_frame, false)
                && exec.func.is_some_and(|f| {
                    rt.active_calls.last().and_then(|c| c.fn_obj) == Some(f)
                });
            let pushed_frame = if skip_push {
                false
            } else if exec.func.is_some() || exec.origin.is_some() {
                let positioned = exec.origin.is_some()
                    || exec.func.is_some_and(|f| {
                        matches!(
                            &rt.heap[f.0].kind,
                            ObjectKind::Function(JsFunction::User { ast, .. })
                                if ast.source.is_some()
                        )
                    });
                rt.active_calls.push(CallFrame {
                    fn_obj: exec.func,
                    label: None,
                    origin: exec.origin.clone(),
                    pos: exec.start_pos,
                    is_constructor: false,
                    positioned,
                });
                true
            } else {
                false
            };
            let run_stop = exec.run(rt, input);
            if pushed_frame {
                rt.active_calls.pop();
            }
            match run_stop {
                Stop::Yield(value) if exec.generator => {
                    rt.continuations.insert(owner, exec);
                    Ok(result(rt, value, false))
                }
                Stop::Forward(step) if exec.generator => {
                    rt.continuations.insert(owner, exec);
                    Ok(step)
                }
                Stop::AwaitReady(promise) if exec.asynchronous => {
                    rt.continuations.insert(owner,exec);
                    wait_ready(rt,owner,output,promise,false);
                    break;
                }
                Stop::Await(value) if exec.asynchronous => {
                    rt.continuations.insert(owner, exec);
                    wait(rt, owner, output, value, false);
                    break;
                }
                Stop::Finish(res) if exec.generator => res.map(|v| result(rt, v, true)),
                Stop::Finish(res) => res,
                _ => Err(rt.throw_str("SyntaxError: invalid suspension")),
            }
        } else {
            match input {
                Input::Return(value) => Ok(result(rt, value, true)),
                Input::Throw(e) => Err(e),
                Input::Next(_) => Ok(result(rt, JsVal::Undefined, true)),
            }
        };
        if let ObjectKind::Generator(state) = &mut rt.heap[owner.0].kind
            && !state.asynchronous
        {
            state.running = false;
            return outcome;
        }
        match outcome {
            Err(e) => rt.settle_promise(output, e, true),
            Ok(v) => rt.settle_promise(output, v, false),
        }
        let ObjectKind::Generator(state) = &mut rt.heap[owner.0].kind else {
            break;
        };
        let Some((p, next)) = state.queue.pop_front() else {
            state.running = false;
            break;
        };
        output = p;
        input = next;
        request = true;
        budget -= 1;
        if budget == 0 {
            let mut pending = std::mem::take(&mut state.queue);
            state.running = false;
            pending.push_front((output, input));
            let error = rt.throw_str("RangeError: generator request limit exceeded");
            for (p, _) in pending {
                rt.settle_promise(p, error.clone(), true);
            }
            break;
        }
    }
    Ok(JsVal::Object(first))
}
