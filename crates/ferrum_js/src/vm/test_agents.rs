//! Optional Test262 concurrent agents. Compiled only with the offline
//! conformance host. No page receives any of these administrative APIs.
use super::*;
use crate::{Interrupt, structured::Snapshot};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
type Value = Result<JsVal, JsVal>;
type Reports = Arc<Mutex<VecDeque<Result<String, String>>>>;
type Broadcast = (Arc<Snapshot>, mpsc::Sender<()>);
pub(super) struct Agent {
    epoch: Instant,
    pub(super) can_block: bool,
    reports: Reports,
    children: Vec<Child>,
    rx: Option<mpsc::Receiver<Broadcast>>,
    leaving: bool,
}
struct Child {
    tx: mpsc::Sender<Broadcast>,
    quit: Interrupt,
    handle: Option<JoinHandle<()>>,
}
impl Drop for Agent {
    fn drop(&mut self) {
        for child in &self.children {
            child.quit.cancel();
        }
        for child in &mut self.children {
            if let Some(h) = child.handle.take() {
                let _ = h.join();
            }
        }
    }
}
impl Agent {
    fn new(can_block: bool) -> Self {
        Self {
            epoch: Instant::now(),
            reports: Arc::default(),
            children: Vec::new(),
            rx: None,
            leaving: false,
            can_block,
        }
    }
}
impl JsRuntime {
    pub fn enable_test_agents(&mut self, host: ObjId, can_block: bool) {
        self.test_agent = Some(Box::new(Agent::new(can_block)));
        self.install_test_agent_bindings(host);
    }
    // Realms on one agent share the queues and deadline, not JS objects.
    pub(super) fn install_test_agent_bindings(&mut self, host: ObjId) {
        let Some(agent) = &self.test_agent else { return };
        let worker = agent.rx.is_some();
        let object = install_common(self, host);
        if worker {
            self.set_native_method(object, "receiveBroadcast", receive);
            self.set_native_method(object, "leaving", |rt, _, _| {
                rt.test_agent.as_mut().unwrap().leaving = true;
                Ok(JsVal::Undefined)
            });
            self.set_native_method(object, "report", |rt, _, args| {
                let msg = rt
                    .checked_text(args.first().unwrap_or(&JsVal::Undefined))?
                    .to_string();
                let reports = &rt.agent().reports;
                let mut queue = reports.lock().unwrap();
                if queue.len() < 1024 && msg.len() <= 65536 {
                    queue.push_back(Ok(msg))
                }
                Ok(JsVal::Undefined)
            });
            return;
        }
        self.set_native_method(object, "start", start);
        self.set_native_method(object, "broadcast", broadcast);
        self.set_native_method(object, "getReport", |rt, _, _| {
            let report = rt.agent().reports.lock().unwrap().pop_front();
            match report {
                Some(Ok(text)) => Ok(JsVal::str(text)),
                Some(Err(err)) => Err(rt.throw_str(format!("Error: agent: {err}"))),
                None => Ok(JsVal::Null),
            }
        });
    }
    fn agent(&self) -> &Agent {
        self.test_agent.as_deref().unwrap()
    }
}
fn install_common(rt: &mut JsRuntime, host: ObjId) -> ObjId {
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(host, "agent", JsVal::Object(obj));
    rt.set_native_method(obj, "sleep", |rt, _, args| {
        let ms = rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?;
        let duration = Duration::from_micros((ms * 1000.) as u64).min(Duration::from_secs(12));
        let end = Instant::now() + duration;
        while !crate::interrupt::requested()
            && Instant::now() < end
            && rt.agent().epoch.elapsed() < Duration::from_secs(20)
        {
            thread::sleep(
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(10)),
            );
        }
        if rt.agent().epoch.elapsed() > Duration::from_secs(20) {
            return Err(rt.throw_str("Error: test agent deadline"));
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(obj, "monotonicNow", |rt, _, _| {
        Ok(JsVal::Number(
            rt.agent().epoch.elapsed().as_secs_f64() * 1000.,
        ))
    });
    obj
}
fn start(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let source = rt
        .checked_text(args.first().unwrap_or(&JsVal::Undefined))?
        .to_string();
    if rt.agent().children.len() >= 16 || source.len() > 256 * 1024 {
        return Err(rt.throw_str("RangeError: test agent limit"));
    }
    let quit = Interrupt::default();
    let control = quit.clone();
    let (tx, rx) = mpsc::channel();
    let (started, ready) = mpsc::channel();
    let reports = rt.agent().reports.clone();
    let epoch = rt.agent().epoch;
    let url = rt.base_url.clone();
    let csp = rt.csp.clone();
    let handle = thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .name("Test262 agent".into())
        .spawn(move || {
            control.run(0, || {
                let mut child = JsRuntime::new_conformance(Document::new(), url, HttpClient::new());
                child.csp = csp;
                child.set_conformance_modules(Rc::default());
                child.test_agent = Some(Box::new(Agent {
                    reports: reports.clone(),
                    epoch,
                    rx: Some(rx),
                    can_block: true,
                    children: Vec::new(),
                    leaving: false,
                }));
                child.install_test262_host();
                let _ = started.send(());
                if let Err(e) = child.eval_script(&source) {
                    if !crate::interrupt::requested() {
                        reports.lock().unwrap().push_back(Err(e));
                    }
                    return;
                }
                while !child.agent().leaving
                    && !crate::interrupt::requested()
                    && epoch.elapsed() < Duration::from_secs(20)
                {
                    if !child.tick_timers_and_raf() {
                        thread::sleep(Duration::from_millis(1))
                    }
                }
            })
        })
        .map_err(|e| rt.throw_str(format!("Error: {e}")))?;
    rt.test_agent.as_mut().unwrap().children.push(Child {
        tx,
        quit,
        handle: Some(handle),
    });
    ready
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| rt.throw_str("Error: agent did not start"))?;
    Ok(JsVal::Undefined)
}
fn broadcast(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let data = rt.alloc_array(vec![
        args.first().cloned().unwrap_or(JsVal::Undefined),
        args.get(1).cloned().unwrap_or(JsVal::Number(0.)),
    ]);
    let (snapshot, _) =
        crate::structured::prepare(rt, &JsVal::Object(data), None, false, 1024 * 1024)?;
    let snapshot = Arc::new(snapshot);
    let (tx, ack) = mpsc::channel();
    let mut count = 0;
    for child in &rt.agent().children {
        if child.tx.send((snapshot.clone(), tx.clone())).is_ok() {
            count += 1
        }
    }
    drop(tx);
    for _ in 0..count {
        ack.recv_timeout(Duration::from_secs(6))
            .map_err(|_| rt.throw_str("Error: agent did not receive broadcast"))?;
    }
    Ok(JsVal::Undefined)
}
fn receive(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let Some(&JsVal::Object(cb)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected callback"));
    };
    let (packet, ack) = loop {
        if crate::interrupt::requested() || rt.agent().epoch.elapsed() > Duration::from_secs(20) {
            return Ok(JsVal::Undefined);
        }
        match rt
            .agent()
            .rx
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_millis(10))
        {
            Ok(packet) => break packet,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Ok(JsVal::Undefined),
        }
    };
    let pair = packet.restore(rt);
    let values = [rt.get_prop(&pair, "0")?, rt.get_prop(&pair, "1")?];
    let _ = ack.send(());
    rt.call_function(cb, JsVal::Undefined, &values)?;
    Ok(JsVal::Undefined)
}
