//! ECMAScript YieldExpression with a delegated iterator. Synchronous
//! generators forward the actual iterator result object. Async generators
//! await the operation and forward only its value.
use super::*;

pub(super) struct Delegation {
    pub(super) cursor: iteration::Cursor,
    key: String,
    operation: Option<Reply>,
}
enum Reply {
    Next,
    Returning,
    AwaitReturn,
    Closing,
}
impl Delegation {
    pub(super) fn new(
        rt: &mut JsRuntime,
        source: &JsVal,
        asynchronous: bool,
        key: String,
    ) -> Result<Self, JsVal> {
        Ok(Self {
            cursor: iteration::Cursor::get(rt, source, asynchronous)?,
            key,
            operation: None,
        })
    }
}

impl Execution {
    pub(super) fn resume_delegate(
        &mut self,
        rt: &mut JsRuntime,
        input: Input,
    ) -> Result<Option<Stop>, JsVal> {
        let mut state = self.delegate.take().unwrap();
        let (reply, step) = if let Some(kind) = state.operation.take() {
            match input {
                Input::Next(step) => (kind, step),
                Input::Throw(e) => return Err(e),
                Input::Return(v) => return Ok(self.unwind(rt, Ok(StmtFlow::Return(v)))),
            }
        } else {
            let (name, arg) = match input {
                Input::Next(v) => ("next", v),
                Input::Throw(v) => ("throw", v),
                Input::Return(v) => ("return", v),
            };
            let (kind, value) = match state.cursor.call(rt, name, std::slice::from_ref(&arg))? {
                Some(v) => (
                    if name == "return" {
                        Reply::Returning
                    } else {
                        Reply::Next
                    },
                    v,
                ),
                None if name == "return" && self.asynchronous => {
                    state.operation = Some(Reply::AwaitReturn);
                    self.delegate = Some(state);
                    return Ok(Some(Stop::Await(arg)));
                }
                None if name == "return" => return Ok(self.unwind(rt, Ok(StmtFlow::Return(arg)))),
                None => {
                    let Some(cleanup) = state.cursor.call(rt, "return", &[])? else {
                        return Err(
                            rt.throw_str("TypeError: no throw method on delegated iterator")
                        );
                    };
                    (Reply::Closing, cleanup)
                }
            };
            if self.asynchronous {
                state.operation = Some(kind);
                self.delegate = Some(state);
                return Ok(Some(Stop::Await(value)));
            }
            (kind, value)
        };
        if matches!(reply, Reply::AwaitReturn) {
            return Ok(self.unwind(rt, Ok(StmtFlow::Return(step))));
        }
        if !matches!(step, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: iterator result must be an object"));
        }
        if matches!(reply, Reply::Closing) {
            return Err(rt.throw_str("TypeError: no throw method on delegated iterator"));
        }
        if !rt.get_prop(&step, "done")?.to_bool() {
            let stop = if self.asynchronous {
                Stop::Yield(rt.get_prop(&step, "value")?)
            } else {
                Stop::Forward(step)
            };
            self.delegate = Some(state);
            return Ok(Some(stop));
        }
        let value = rt.get_prop(&step, "value")?;
        if matches!(reply, Reply::Returning) {
            return Ok(self.unwind(rt, Ok(StmtFlow::Return(value))));
        }
        rt.define_var(self.root, &state.key, value, VarKind::Let);
        Ok(None)
    }
}
