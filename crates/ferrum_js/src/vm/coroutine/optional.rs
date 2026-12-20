//! Optional chain lowering for resumable expressions. Every optional
//! boundary jumps over all remaining keys and arguments in *this* chain,
//! so even the operands of await/yield remain unevaluated on a short cut.
use super::*;

impl Compiler {
    pub(super) fn optional(&mut self, expr: JsExpr, delete: bool) -> (JsExpr, JsExpr) {
        use JsExpr::*;
        let mut exits = Vec::new();
        let result = self.temp();
        let receiver = self.temp();
        self.emit(Op::Store(
            result.clone(),
            if delete { Bool(true) } else { Undefined },
        ));
        self.emit(Op::Store(receiver.clone(), Undefined));
        let (value, base) = self.chain_segment(expr, &mut exits);
        let value = if delete {
            Delete(Box::new(value))
        } else {
            value
        };
        self.emit(Op::Store(result.clone(), value));
        self.emit(Op::Store(receiver.clone(), base));
        for i in exits {
            self.patch(i);
        }
        (Ident(result.into()), Ident(receiver.into()))
    }

    fn chain_segment(&mut self, mut expr: JsExpr, exits: &mut Vec<usize>) -> (JsExpr, JsExpr) {
        use JsExpr::*;
        if ferrum_platform::stack_is_low() {
            self.too_deep = true;
            return (Undefined, Undefined);
        }
        match &mut expr {
            Member(m) => {
                let obj = std::mem::replace(&mut m.object, Undefined);
                let prop = std::mem::take(&mut m.prop);
                let optional = m.optional;
                let pos = m.pos;
                let (base, receiver) = self.chain_base(obj, optional, exits);
                (
                    Member(Box::new(MemberExpr {
                        object: base,
                        prop,
                        optional: false,
                        pos,
                        ic: MemberIc::new(),
                    })),
                    receiver,
                )
            }
            Index {
                object,
                index,
                optional,
                pos,
            } => {
                let obj = std::mem::replace(&mut **object, Undefined);
                let idx = std::mem::replace(&mut **index, Undefined);
                let optional = *optional;
                let pos = *pos;
                let (base, receiver) = self.chain_base(obj, optional, exits);
                let index = Box::new(self.capture(idx));
                (
                    Index {
                        object: Box::new(base),
                        index,
                        optional: false,
                        pos,
                    },
                    receiver,
                )
            }
            Call(call) if !matches!(call.callee, Super) => {
                let callee = std::mem::replace(&mut call.callee, Undefined);
                let args = std::mem::take(&mut call.args);
                let optional = call.optional;
                let pos = call.pos;
                let (target, receiver) = self.chain_segment(callee, exits);
                let target = self.store(target);
                if optional {
                    exits.push(self.emit(Op::Branch(Test::Nullish, target.clone(), 0)));
                }
                let args = self.args(args.into_vec());
                let result = self.temp();
                self.emit(Op::Invoke(result.clone(), target, receiver, args, pos));
                (Ident(result.into()), Undefined)
            }
            OptionalChain(inner) => {
                let inner = std::mem::replace(&mut **inner, Undefined);
                self.optional(inner, false)
            }
            _ => (self.expr(expr), Undefined),
        }
    }

    fn chain_base(
        &mut self,
        expr: JsExpr,
        optional: bool,
        exits: &mut Vec<usize>,
    ) -> (JsExpr, JsExpr) {
        if matches!(expr, JsExpr::Super) {
            return (expr, JsExpr::This);
        }
        let (value, _) = self.chain_segment(expr, exits);
        let receiver = self.store(value);
        if optional {
            exits.push(self.emit(Op::Branch(Test::Nullish, receiver.clone(), 0)));
        }
        (receiver.clone(), receiver)
    }
}
