use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Shortest,
    Longest,
    Strict,
}
#[derive(Clone)]
pub(super) struct Zip {
    mode: Mode,
    keys: Option<Vec<String>>,
    padding: Vec<JsVal>,
}

impl Zip {
    pub(super) fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        for v in &self.padding {
            trace_value(v, mark)
        }
    }
    pub(super) fn advance(
        &self,
        rt: &mut JsRuntime,
        records: &mut [Record],
    ) -> Result<Option<JsVal>, JsVal> {
        if records.is_empty() {
            return Ok(None);
        }
        let mut values = Vec::with_capacity(records.len());
        let mut any = false;
        for (index, it) in records.iter_mut().enumerate() {
            if let Some(v) = it.step(rt, true)? {
                any = true;
                values.push(v);
                continue;
            }
            match self.mode {
                Mode::Shortest => return Ok(None),
                Mode::Strict => {
                    if index != 0 {
                        return Err(rt.throw_str("TypeError: zip input lengths differ"));
                    }
                    for other in records.iter_mut().skip(1) {
                        if other.step(rt, false)?.is_some() {
                            return Err(rt.throw_str("TypeError: zip input lengths differ"));
                        }
                    }
                    return Ok(None);
                }
                Mode::Longest => values.push(self.padding[index].clone()),
            }
        }
        if !any {
            return Ok(None);
        }
        let out = if let Some(keys) = &self.keys {
            let id = rt.alloc_obj(None, ObjectKind::Ordinary);
            for (key, v) in keys.iter().zip(values) {
                rt.set_prop_raw(id, key, v)
            }
            id
        } else {
            rt.alloc_array(values)
        };
        Ok(Some(JsVal::Object(out)))
    }
    fn options(rt: &mut JsRuntime, arg: &JsVal, keyed: bool) -> Result<(Self, JsVal), JsVal> {
        let mut mode = Mode::Shortest;
        let mut padding = JsVal::Undefined;
        if !matches!(arg, JsVal::Undefined) {
            object(rt, arg)?;
            mode = match rt.get_prop(arg, "mode")? {
                JsVal::Undefined => Mode::Shortest,
                JsVal::Str(s) if &*s == "shortest" => Mode::Shortest,
                JsVal::Str(s) if &*s == "longest" => Mode::Longest,
                JsVal::Str(s) if &*s == "strict" => Mode::Strict,
                _ => return Err(rt.throw_str("TypeError: invalid zip mode")),
            };
            if mode == Mode::Longest {
                padding = rt.get_prop(arg, "padding")?;
                if !matches!(padding, JsVal::Undefined | JsVal::Object(_)) {
                    return Err(rt.throw_str("TypeError: invalid zip padding"));
                }
            }
        }
        Ok((
            Self {
                mode,
                keys: keyed.then(Vec::new),
                padding: Vec::new(),
            },
            padding,
        ))
    }

    fn load(
        &mut self,
        rt: &mut JsRuntime,
        id: ObjId,
        pad: JsVal,
        records: &mut Vec<Record>,
        outer: &mut Option<Record>,
    ) -> Result<(), JsVal> {
        let source = JsVal::Object(id);
        if let Some(keys) = &mut self.keys {
            for key in rt.checked_keys(&source, false, true)? {
                if !rt.checked_slot(id, &key)?.is_some_and(|d| d.enumerable) {
                    continue;
                }
                let value = rt.get_prop(&source, &key)?;
                if matches!(value, JsVal::Undefined) {
                    continue;
                }
                if keys.len() >= MAX_ITEMS {
                    return Err(rt.throw_str("RangeError: too many iterators"));
                }
                keys.push(key);
                records.push(Record::flattenable(rt, &value, false)?);
            }
        } else {
            let it = outer.insert(Record::get(rt, &source)?);
            while let Some(value) = it.step(rt, true)? {
                if records.len() >= MAX_ITEMS {
                    return Err(rt.throw_str("RangeError: too many iterators"));
                }
                records.push(Record::flattenable(rt, &value, false)?);
            }
        }
        if self.mode != Mode::Longest {
            return Ok(());
        }
        if matches!(pad, JsVal::Undefined) {
            self.padding.resize(records.len(), JsVal::Undefined);
        } else if let Some(keys) = &self.keys {
            for key in keys {
                self.padding.push(rt.get_prop(&pad, key)?)
            }
        } else {
            let mut input = Record::get(rt, &pad)?;
            for _ in 0..records.len() {
                self.padding
                    .push(input.step(rt, true)?.unwrap_or(JsVal::Undefined));
            }
            input.close(rt)?;
        }
        Ok(())
    }
}
pub(super) fn build(rt: &mut JsRuntime, a: &[JsVal], keyed: bool) -> ValueResult {
    let obj = object(rt, arg(a, 0))?;
    let (mut zip, pad) = Zip::options(rt, arg(a, 1), keyed)?;
    let mut iters = Vec::new();
    let mut outer = None;
    if let Err(e) = zip.load(rt, obj, pad, &mut iters, &mut outer) {
        let result = lazy::close_all(rt, &mut iters, Err(e));
        return match outer {
            Some(mut outer) => outer.finish(rt, result),
            None => result,
        };
    }
    suspend(rt, Helper::zip(iters, zip))
}
