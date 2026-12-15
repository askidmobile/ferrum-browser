use super::*;

type Step = Result<Option<JsVal>, JsVal>;
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Map,
    Filter,
    FlatMap,
    Drop,
    Take,
    Chunks,
    Windows,
}

#[derive(Clone)]
enum Operation {
    Callback {
        kind: Kind,
        callback: ObjId,
        index: f64,
    },
    Count {
        take: bool,
        left: f64,
    },
    Buffer {
        buffer: VecDeque<JsVal>,
        size: usize,
        windows: bool,
        partial: bool,
    },
    Concat(VecDeque<(ObjId, ObjId)>),
    Zip(zip::Zip),
}
#[derive(Clone)]
pub(super) struct Helper {
    pub(super) started: bool,
    iters: Vec<Record>,
    operation: Operation,
}

pub(super) fn close_all<T>(
    rt: &mut JsRuntime,
    records: &mut [Record],
    mut outcome: Result<T, JsVal>,
) -> Result<T, JsVal> {
    for it in records.iter_mut().rev() {
        outcome = it.finish(rt, outcome)
    }
    outcome
}

impl Helper {
    fn new(iters: Vec<Record>, operation: Operation) -> Self {
        Self {
            started: false,
            iters,
            operation,
        }
    }
    pub(super) fn zip(records: Vec<Record>, zip: zip::Zip) -> Self {
        Self::new(records, Operation::Zip(zip))
    }
    pub(super) fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        for it in &self.iters {
            it.trace(mark)
        }
        match &self.operation {
            Operation::Callback { callback, .. } => mark(*callback),
            Operation::Buffer { buffer, .. } => {
                for item in buffer {
                    trace_value(item, mark)
                }
            }
            Operation::Zip(z) => z.trace(mark),
            Operation::Concat(rest) => {
                for &(obj, method) in rest {
                    mark(obj);
                    mark(method)
                }
            }
            _ => {}
        }
    }
    pub(super) fn finish<T>(
        &mut self,
        rt: &mut JsRuntime,
        outcome: Result<T, JsVal>,
    ) -> Result<T, JsVal> {
        close_all(rt, &mut self.iters, outcome)
    }
    pub(super) fn advance(&mut self, rt: &mut JsRuntime) -> Step {
        self.started = true;
        let iters = &mut self.iters;
        match &mut self.operation {
            Operation::Zip(zip) => zip.advance(rt, iters),
            Operation::Concat(rest) => loop {
                if let Some(iter) = iters.last_mut() {
                    if let Some(v) = iter.step(rt, true)? {
                        return Ok(Some(v));
                    }
                    iters.pop();
                }
                let Some((obj, method)) = rest.pop_front() else {
                    return Ok(None);
                };
                iters.push(Record::using(
                    rt,
                    &JsVal::Object(obj),
                    JsVal::Object(method),
                )?);
            },
            Operation::Count { take, left } => {
                if *take {
                    if *left == 0. {
                        return Ok(None);
                    }
                    *left -= 1.;
                } else {
                    while *left > 0. {
                        *left -= 1.;
                        if iters[0].step(rt, false)?.is_none() {
                            return Ok(None);
                        }
                    }
                }
                iters[0].step(rt, true)
            }
            Operation::Callback {
                kind,
                callback,
                index,
            } => loop {
                if iters.len() == 2 {
                    if let Some(v) = iters[1].step(rt, true)? {
                        return Ok(Some(v));
                    }
                    iters.pop();
                }
                let Some(value) = iters[0].step(rt, true)? else {
                    return Ok(None);
                };
                let mapped = rt.call_function(
                    *callback,
                    JsVal::Undefined,
                    &[value.clone(), JsVal::Number(*index)],
                )?;
                *index += 1.;
                match kind {
                    Kind::Map => return Ok(Some(mapped)),
                    Kind::Filter => {
                        if mapped.to_bool() {
                            return Ok(Some(value));
                        }
                    }
                    Kind::FlatMap => iters.push(Record::flattenable(rt, &mapped, false)?),
                    _ => unreachable!(),
                }
            },
            Operation::Buffer {
                buffer,
                size,
                windows,
                partial,
            } => loop {
                if let Some(v) = iters[0].step(rt, true)? {
                    if buffer.len() == *size {
                        buffer.pop_front();
                    }
                    if buffer.len() >= MAX_ITEMS {
                        return Err(rt.throw_str("RangeError: iterator buffer too large"));
                    }
                    buffer.push_back(v);
                    if buffer.len() < *size {
                        continue;
                    }
                } else if buffer.is_empty() || !*partial || buffer.len() >= *size {
                    return Ok(None);
                }
                let values = if *windows && buffer.len() == *size {
                    buffer.iter().cloned().collect()
                } else {
                    buffer.drain(..).collect()
                };
                return Ok(Some(JsVal::Object(rt.alloc_array(values))));
            },
        }
    }
}

fn operation(rt: &mut JsRuntime, kind: Kind, a: &[JsVal]) -> Result<Operation, JsVal> {
    let first = arg(a, 0);
    match kind {
        Kind::Map | Kind::Filter | Kind::FlatMap => Ok(Operation::Callback {
            kind,
            callback: callable(rt, first)?,
            index: 0.,
        }),
        Kind::Take | Kind::Drop => {
            let n = rt.number_checked(first)?;
            if n.is_nan() || n.trunc() < 0. || (n.is_finite() && n > 9_007_199_254_740_991.) {
                return Err(rt.throw_str("RangeError: invalid iterator limit"));
            }
            Ok(Operation::Count {
                take: kind == Kind::Take,
                left: n.trunc(),
            })
        }
        Kind::Chunks | Kind::Windows => {
            let size = match first {
                JsVal::Number(n) if n.fract() == 0. => *n,
                _ => return Err(rt.throw_str("TypeError: expected integral iterator size")),
            };
            if !(1.0..=u32::MAX as f64).contains(&size) {
                return Err(rt.throw_str("RangeError: invalid iterator size"));
            }
            let windows = kind == Kind::Windows;
            let partial = if windows {
                match arg(a, 1) {
                    JsVal::Undefined => false,
                    JsVal::Str(s) if &**s == "only-full" => false,
                    JsVal::Str(s) if &**s == "allow-partial" => true,
                    _ => return Err(rt.throw_str("TypeError: invalid window policy")),
                }
            } else {
                true
            };
            Ok(Operation::Buffer {
                size: size as usize,
                windows,
                partial,
                buffer: VecDeque::new(),
            })
        }
    }
}
fn create(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], kind: Kind) -> ValueResult {
    let mut it = Record::unopened(object(rt, &this)?);
    let op = match operation(rt, kind, a) {
        Ok(op) => op,
        Err(e) => return it.finish(rt, Err(e)),
    };
    it.open(rt)?;
    suspend(rt, Helper::new(vec![it], op))
}

pub(super) fn concat(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> ValueResult {
    let mut rest = VecDeque::new();
    for v in a {
        let id = object(rt, v)?;
        let method = rt.get_prop(v, "@@iterator")?;
        rest.push_back((id, callable(rt, &method)?));
    }
    suspend(rt, Helper::new(Vec::new(), Operation::Concat(rest)))
}
pub(super) fn install(rt: &mut JsRuntime, p: ObjId) {
    macro_rules! lazy {
        ($name:literal,$op:ident) => {
            rt.set_native_method(p, $name, |rt, t, a| create(rt, t, a, Kind::$op))
        };
    }
    lazy!("map", Map);
    lazy!("filter", Filter);
    lazy!("flatMap", FlatMap);
    lazy!("take", Take);
    lazy!("drop", Drop);
    lazy!("chunks", Chunks);
    lazy!("windows", Windows);
}
