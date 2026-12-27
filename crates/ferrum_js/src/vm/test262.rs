//! Bindings installed explicitly by the offline Test262 worker. A native
//! function always runs in its defining realm, even after being extracted.
use super::*;

impl JsRuntime {
    pub fn install_test262_host(&mut self) -> ObjId {
        let host = self.alloc_plain_obj();
        self.set_prop_raw(host, "global", JsVal::Object(self.global_obj));
        self.set_native_method(host, "createRealm", |rt, _, _| {
            let realm = crate::realms::create_test_realm(rt)
                .ok_or_else(|| rt.throw_str("RangeError: Test262 realm limit"))?;
            Ok(JsVal::Object(
                rt.with_realm(realm, Self::install_test262_host),
            ))
        });
        self.set_native_method(host, "evalScript", |rt, _, args| {
            let Some(JsVal::Str(source)) = args.first() else {
                return Err(rt.throw_str("TypeError: evalScript requires script source"));
            };
            let url = rt.current_default_script_url();
            let budget = rt.current_ast_budget();
            let (script, origin) = parse_script_with_budget(source, Some(&url), budget)
                .map_err(|e| rt.throw_str(crate::parser::format_compile_error(&e).into_owned()))?;
            // Script semantics, including persistent global lexical bindings.
            // A nested invocation shares its caller's remaining budget.
            rt.eval_parsed_with_origin(&script, Some(origin), rt.step_budget)
        });
        self.set_native_method(host, "detachArrayBuffer", |rt, _, args| {
            if let Some(&JsVal::Object(id)) = args.first()
                && rt.detach_array_buffer(id)
            {
                return Ok(JsVal::Undefined);
            }
            Err(rt.throw_str("TypeError: expected transferable ArrayBuffer"))
        });
        self.set_hidden(self.global_obj, "$262", JsVal::Object(host));
        self.install_test_agent_bindings(host);
        // Keep stdout reserved for the worker protocol. All realms of a
        // single test share its bounded diagnostic and async completion log.
        self.set_native_method(self.global_obj, "print", |rt, _, args| {
            if rt.console.len() < 256 {
                let text = args
                    .iter()
                    .take(16)
                    .map(|v| rt.val_to_string(v).chars().take(512).collect::<String>())
                    .collect::<Vec<_>>()
                    .join(" ");
                rt.console.push(ConsoleEntry {
                    level: LogLevel::Log,
                    text,
                });
            }
            Ok(JsVal::Undefined)
        });
        host
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_net::CspPolicy;

    #[test]
    fn nested_realms_keep_the_offline_policy_and_the_current_agent() {
        let mut rt = JsRuntime::new_conformance(
            Document::new(),
            Url::parse("https://test262.invalid/host.js").unwrap(),
            HttpClient::new(),
        );
        rt.csp = Some(CspPolicy::parse("default-src 'none'; connect-src 'none'"));
        let host = rt.install_test262_host();
        rt.enable_test_agents(host, false);
        let value = rt.eval_script(r#"
            const other = $262.createRealm().createRealm();
            let blocked = false;
            try { other.global.eval('1') } catch (e) { blocked = e instanceof other.global.EvalError; }
            blocked && other.agent !== $262.agent &&
                other.agent.monotonicNow() >= 0 && typeof other.agent.start === "function" &&
                typeof other.agent.receiveBroadcast === "undefined"
        "#).unwrap();
        assert!(value.to_bool());
        assert_eq!(rt.realms.current, 0);
    }
}
