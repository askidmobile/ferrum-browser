//! Iterator state lives in the enclosing loop frame across any number of
//! yielded values, awaited Promises or intervening try/finally blocks.
use super::*;

pub(super) enum Items {
    Keys(iteration::Properties),
    Sync(iteration::Record),
    Async(iteration::Cursor),
}
impl Items {
    pub(super) fn open(
        rt: &mut JsRuntime,
        source: &JsVal,
        is_of: bool,
        is_await: bool,
    ) -> Result<Self, JsVal> {
        if is_await {
            Ok(Self::Async(iteration::Cursor::get(rt, source, true)?))
        } else if is_of {
            Ok(Self::Sync(iteration::Record::get(rt, source)?))
        } else {
            Ok(Self::Keys(iteration::Properties::open(rt, source)?))
        }
    }
    pub(super) fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        match self {
            Self::Keys(keys) => keys.trace(mark),
            Self::Sync(s) => s.trace(mark),
            Self::Async(a) => a.trace(mark),
        }
    }
}

pub(super) enum Resume {
    Next,
    Closing(Flow),
}
impl Execution {
    pub(super) fn item(&mut self, rt: &mut JsRuntime) -> Result<Option<Stop>, JsVal> {
        let Op::NextItem(pat, kind, end) = &self.code[self.pc - 1] else {
            unreachable!()
        };
        let f = self.frames.last_mut().expect("loop");
        // An abrupt next(), done getter or value getter does not invoke
        // return(). An abrupt binding or body does.
        f.in_body = false;
        let v = match f.items.as_mut().expect("iterable") {
            Items::Keys(keys) => keys.next(rt)?,
            Items::Sync(record) => record.step(rt, true)?,
            Items::Async(record) => {
                let Some(reply) = self.reply.take() else {
                    let v = record.call(rt, "next", &[])?.expect("next");
                    self.pending = Some(Resume::Next);
                    return Ok(Some(Stop::Await(v)));
                };
                if !matches!(reply, JsVal::Object(_)) {
                    return Err(rt.throw_str("TypeError: iterator result is not an object"));
                }
                if rt.get_prop(&reply, "done")?.to_bool() {
                    None
                } else {
                    Some(rt.get_prop(&reply, "value")?)
                }
            }
        };
        if let Some(value) = v {
            f.in_body = true;
            rt.bind_pattern(self.env, pat, value, *kind, &self.this)?;
        } else {
            self.pc = *end;
        }
        Ok(None)
    }
    pub(super) fn resume_loop(
        &mut self,
        rt: &mut JsRuntime,
        state: Resume,
        input: Input,
    ) -> Option<Stop> {
        match state {
            Resume::Next => match input {
                Input::Next(v) => {
                    self.reply = Some(v);
                    self.pc -= 1;
                    None
                }
                Input::Throw(e) => self.unwind(rt, Err(e)),
                Input::Return(v) => self.unwind(rt, Ok(StmtFlow::Return(v))),
            },
            Resume::Closing(saved) => {
                let flow = if saved.is_err() {
                    saved
                } else {
                    match input {
                        Input::Throw(e) => Err(e),
                        Input::Next(JsVal::Object(_)) => saved,
                        _ => Err(rt.throw_str("TypeError: iterator.return must return an object")),
                    }
                };
                self.unwind(rt, flow)
            }
        }
    }
}
