//! Integration tests for W3C DOM XPath 1.0 (`document.evaluate`, `XPathResult`, `XPathExpression`, `XPathEvaluator`).

use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn run_js(html: &str, script: &str) -> String {
    let mut rt = JsRuntime::new(
        parse_html(html),
        Url::parse("https://site.test/").unwrap(),
        HttpClient::new(),
    );
    let val = rt
        .eval_script(script)
        .unwrap_or_else(|e| panic!("JS error: {e}"));
    rt.val_to_string(&val)
}

#[test]
fn xpath_constants_interfaces_and_vkvideo_patterns() {
    let html = r#"<!DOCTYPE html>
    <html><body>
        <div id="app" data-role="root">
            <section class="feed">
                <a class="card" href="/v1">First Video</a>
                <a class="card" href="/v2">Second Video</a>
                <a class="card" href="/v3">Third Video</a>
            </section>
        </div>
    </body></html>"#;

    let out = run_js(
        html,
        r#"
        const names = [
            ['ANY_TYPE', 0],
            ['NUMBER_TYPE', 1],
            ['STRING_TYPE', 2],
            ['BOOLEAN_TYPE', 3],
            ['UNORDERED_NODE_ITERATOR_TYPE', 4],
            ['ORDERED_NODE_ITERATOR_TYPE', 5],
            ['UNORDERED_NODE_SNAPSHOT_TYPE', 6],
            ['ORDERED_NODE_SNAPSHOT_TYPE', 7],
            ['ANY_UNORDERED_NODE_TYPE', 8],
            ['FIRST_ORDERED_NODE_TYPE', 9],
        ];
        for (const [k, v] of names) {
            if (XPathResult[k] !== v) throw new Error('ctor const ' + k);
            if (XPathResult.prototype[k] !== v) throw new Error('proto const ' + k);
        }

        // Illegal constructors
        let illegalRes = false;
        try { new XPathResult(); } catch (e) { illegalRes = e instanceof TypeError; }
        let illegalExpr = false;
        try { new XPathExpression(); } catch (e) { illegalExpr = e instanceof TypeError; }
        if (!illegalRes || !illegalExpr) throw new Error('illegal ctors');

        // Exact vkvideo / Top.Mail.Ru patterns
        const first = document.evaluate(
            "//a[@class='card']",
            document,
            null,
            XPathResult.FIRST_ORDERED_NODE_TYPE,
            null
        ).singleNodeValue;
        if (!first || first.textContent !== 'First Video') throw new Error('FIRST_ORDERED_NODE_TYPE');

        const snap = document.evaluate(
            "//a[@class='card']",
            document,
            null,
            XPathResult.ORDERED_NODE_SNAPSHOT_TYPE,
            null
        );
        const texts = [];
        for (let i = 0; i < snap.snapshotLength; i++) {
            texts.push(snap.snapshotItem(i).textContent);
        }
        if (snap.snapshotItem(99) !== null) throw new Error('oob snapshotItem');
        if (snap.snapshotItem(-1) !== null) throw new Error('neg snapshotItem');

        // XPathEvaluator + XPathExpression + result reuse
        const ev = new XPathEvaluator();
        const expr = ev.createExpression("count(//a[@class='card'])", null);
        const r1 = expr.evaluate(document, XPathResult.ANY_TYPE, null);
        if (r1.resultType !== XPathResult.NUMBER_TYPE || r1.numberValue !== 3) throw new Error('ANY number');

        const r2 = document.evaluate("string(//a[2])", document, null, XPathResult.ANY_TYPE, r1);
        if (r2 !== r1 || r2.resultType !== XPathResult.STRING_TYPE || r2.stringValue !== 'Second Video') {
            throw new Error('reuse result');
        }

        const r3 = document.evaluate("boolean(//a[@href='/v3'])", document, null, XPathResult.ANY_TYPE, null);
        if (r3.resultType !== XPathResult.BOOLEAN_TYPE || r3.booleanValue !== true) {
            throw new Error('ANY boolean');
        }

        const r4 = document.evaluate("//a", document, null, XPathResult.ANY_TYPE, null);
        if (r4.resultType !== XPathResult.UNORDERED_NODE_ITERATOR_TYPE) throw new Error('ANY nodeset');

        texts.join('|');
        "#,
    );
    assert_eq!(out, "First Video|Second Video|Third Video");
}

#[test]
fn xpath_type_errors_and_iterator_invalidation() {
    let html = r#"<!DOCTYPE html><html><body><ul id="list"><li>A</li><li>B</li><li>C</li></ul></body></html>"#;
    let out = run_js(
        html,
        r#"
        function expectDomTypeErr(fn, label) {
            try {
                fn();
                throw new Error('expected throw for ' + label);
            } catch (e) {
                if (!(e instanceof DOMException)) throw new Error(label + ' not DOMException: ' + e);
                if (e.name !== 'TypeError' || e.code !== 52) {
                    throw new Error(label + ' wrong err: ' + e.name + ':' + e.code);
                }
            }
        }

        const numRes = document.evaluate('1 + 2', document, null, XPathResult.NUMBER_TYPE, null);
        expectDomTypeErr(() => numRes.stringValue, 'num.stringValue');
        expectDomTypeErr(() => numRes.booleanValue, 'num.booleanValue');
        expectDomTypeErr(() => numRes.singleNodeValue, 'num.singleNodeValue');
        expectDomTypeErr(() => numRes.snapshotLength, 'num.snapshotLength');
        expectDomTypeErr(() => numRes.iterateNext(), 'num.iterateNext');
        expectDomTypeErr(() => numRes.snapshotItem(0), 'num.snapshotItem');
        if (numRes.invalidIteratorState !== false) throw new Error('non-iter invalidIteratorState');

        // Requesting node-set type for a scalar expression -> DOMException TypeError (52)
        expectDomTypeErr(
            () => document.evaluate('42', document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null),
            'scalar as singleNode'
        );

        // Iterator valid before mutation, invalid after mutation
        const it = document.evaluate('//li', document, null, XPathResult.ORDERED_NODE_ITERATOR_TYPE, null);
        const snap = document.evaluate('//li', document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
        if (it.invalidIteratorState !== false) throw new Error('should be valid initially');
        const first = it.iterateNext();
        if (!first || first.textContent !== 'A') throw new Error('first iter item');

        // Mutate document
        const li = document.createElement('li');
        li.textContent = 'D';
        document.getElementById('list').appendChild(li);

        if (it.invalidIteratorState !== true) throw new Error('should be invalid after mutation');
        let invalidThrown = false;
        try {
            it.iterateNext();
        } catch (e) {
            invalidThrown = (e instanceof DOMException) && e.name === 'InvalidStateError' && e.code === 11;
        }
        if (!invalidThrown) throw new Error('expected InvalidStateError');

        // Snapshot remains usable after mutation
        if (snap.snapshotLength !== 3 || snap.snapshotItem(2).textContent !== 'C') {
            throw new Error('snapshot corrupted');
        }
        'ok';
        "#,
    );
    assert_eq!(out, "ok");
}

#[test]
fn xpath_axes_predicates_and_reverse_proximity() {
    let html = r#"<!DOCTYPE html>
    <html><body>
        <div id="outer">
            <div id="inner">
                <span id="s1">1</span>
                <span id="s2">2</span>
                <!-- hello comment -->
                <span id="s3">3</span>
            </div>
            <p id="after">after-p</p>
        </div>
    </body></html>"#;

    let out = run_js(
        html,
        r#"
        const s2 = document.getElementById('s2');
        const evalOne = (xp, ctx = document) =>
            document.evaluate(xp, ctx, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        const evalAllIds = (xp, ctx = document) => {
            const snap = document.evaluate(xp, ctx, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
            const arr = [];
            for (let i = 0; i < snap.snapshotLength; i++) {
                const n = snap.snapshotItem(i);
                arr.push(n.id || n.nodeName);
            }
            return arr.join(',');
        };

        // Reverse-axis proximity: ancestor::div[1] is innermost (#inner), (ancestor::div)[1] is outermost (#outer)
        if (evalOne('ancestor::div[1]', s2).id !== 'inner') throw new Error('ancestor[1]');
        if (evalOne('(ancestor::div)[1]', s2).id !== 'outer') throw new Error('(ancestor)[1]');
        if (evalOne('ancestor::div[2]', s2).id !== 'outer') throw new Error('ancestor[2]');

        // ancestor-or-self
        if (evalOne('ancestor-or-self::*[1]', s2).id !== 's2') throw new Error('ancestor-or-self[1]');
        if (evalOne('ancestor-or-self::*[2]', s2).id !== 'inner') throw new Error('ancestor-or-self[2]');

        // parent & self
        if (evalOne('..', s2).id !== 'inner') throw new Error('..');
        if (evalOne('.', s2).id !== 's2') throw new Error('.');

        // preceding-sibling & following-sibling
        if (evalOne('preceding-sibling::span[1]', s2).id !== 's1') throw new Error('preceding-sibling');
        if (evalOne('following-sibling::span[1]', s2).id !== 's3') throw new Error('following-sibling');

        // following & preceding
        if (evalAllIds('following::*', s2) !== 's3,after') throw new Error('following: ' + evalAllIds('following::*', s2));
        if (evalOne('preceding::span[1]', document.getElementById('after')).id !== 's3') throw new Error('preceding[1]');
        if (evalOne('(preceding::span)[1]', document.getElementById('after')).id !== 's1') throw new Error('(preceding)[1]');

        // comment() & text() & processing-instruction() & namespace::
        const cmt = evalOne('//comment()');
        if (!cmt || cmt.nodeValue.trim() !== 'hello comment') throw new Error('comment()');
        if (evalOne('//span[@id="s2"]/text()').nodeValue !== '2') throw new Error('text()');
        if (document.evaluate('count(//processing-instruction())', document, null, XPathResult.NUMBER_TYPE, null).numberValue !== 0) {
            throw new Error('pi()');
        }
        if (document.evaluate('count(namespace::*)', s2, null, XPathResult.NUMBER_TYPE, null).numberValue !== 0) {
            throw new Error('namespace::');
        }

        // Attribute axis (@)
        const attr = evalOne('@id', s2);
        if (!attr || attr.nodeType !== 2 || attr.name !== 'id' || attr.value !== 's2') {
            throw new Error('attr node');
        }

        // HTML case-insensitivity
        if (evalOne('//SPAN[@ID="s3"]').id !== 's3') throw new Error('HTML case-insensitive');

        // //span[1] vs (//span)[1]
        if (evalAllIds('//span[1]') !== 's1') throw new Error('//span[1]');
        if (evalAllIds('(//span)[2]') !== 's2') throw new Error('(//span)[2]');

        // Union | (deduplicated & document order)
        if (evalAllIds('//span[@id="s3"] | //span[@id="s1"] | //span[@id="s3"]') !== 's1,s3') {
            throw new Error('union order/dedup');
        }
        'ok';
        "#,
    );
    assert_eq!(out, "ok");
}

#[test]
fn xpath_operators_disambiguation_and_all_core_functions() {
    let html = r#"<!DOCTYPE html>
    <html lang="en-US"><body>
        <div id="nums">
            <item>10</item>
            <item>20</item>
            <item>30</item>
        </div>
        <div id="nested"><div id="child-div">ok</div></div>
        <p id="p1" xml:lang="fr-CA">  hello   world  </p>
    </body></html>"#;

    let out = run_js(
        html,
        r#"
        const num = (xp, ctx = document) =>
            document.evaluate(xp, ctx, null, XPathResult.NUMBER_TYPE, null).numberValue;
        const str = (xp, ctx = document) =>
            document.evaluate(xp, ctx, null, XPathResult.STRING_TYPE, null).stringValue;
        const bool = (xp, ctx = document) =>
            document.evaluate(xp, ctx, null, XPathResult.BOOLEAN_TYPE, null).booleanValue;

        // Arithmetic & precedence & unary minus
        if (num('1 + 2 * 3') !== 7) throw new Error('mul prec');
        if (num('(1 + 2) * 3') !== 9) throw new Error('parens');
        if (num('10 div 4') !== 2.5) throw new Error('div');
        if (num('10 mod 3') !== 1) throw new Error('mod');
        if (num('-5 mod 2') !== -1) throw new Error('neg mod');
        if (num('--5') !== 5) throw new Error('double neg');

        // Lexer disambiguation: `div` as element name AND as operator
        if (str('//div[@id="nested"]/div') !== 'ok') throw new Error('div as element');
        if (num('count(//div) div 2') !== 1.5) throw new Error('div as op after )');

        // Comparisons (incl. node-set vs scalar/node-set/boolean)
        if (!bool('//item = 20')) throw new Error('ns = num');
        if (!bool('//item != 20')) throw new Error('ns != num (existential)');
        if (!bool('//item > 25')) throw new Error('ns > num');
        if (bool('//item > 35')) throw new Error('ns > 35');
        if (!bool('1 < 2 and 2 <= 2 and 3 > 2 and 3 >= 3')) throw new Error('relational');
        if (!bool('false() or true()')) throw new Error('or');

        // Node-set functions: last, position, count, id, local-name, namespace-uri, name
        if (str('//item[last()]') !== '30') throw new Error('last()');
        if (str('//item[position() = 2]') !== '20') throw new Error('position()');
        if (num('count(//item)') !== 3) throw new Error('count()');
        if (str('id("p1")/@id') !== 'p1') throw new Error('id()');
        if (str('local-name(//div[@id="nums"])') !== 'div') throw new Error('local-name()');
        if (str('name(//div[@id="nums"])') !== 'div') throw new Error('name()');
        if (str('namespace-uri(//div[@id="nums"])') !== 'http://www.w3.org/1999/xhtml') {
            throw new Error('namespace-uri()');
        }

        // String functions
        if (str('concat("a", "-", "b", "-", 3)') !== 'a-b-3') throw new Error('concat');
        if (!bool('starts-with("ferrum", "fer")')) throw new Error('starts-with');
        if (!bool('contains("ferrum", "rru")')) throw new Error('contains');
        if (str('substring-before("2026-12-18", "-")') !== '2026') throw new Error('substring-before');
        if (str('substring-after("2026-12-18", "-")') !== '12-18') throw new Error('substring-after');
        if (str('substring("12345", 2, 3)') !== '234') throw new Error('substring 3');
        if (str('substring("12345", 2)') !== '2345') throw new Error('substring 2');
        if (str('substring("12345", 1.5, 2.6)') !== '234') throw new Error('substring round');
        if (str('substring("12345", 0, 3)') !== '12') throw new Error('substring <=0');
        if (num('string-length("привет")') !== 6) throw new Error('string-length unicode');
        if (str('normalize-space(//p[@id="p1"])') !== 'hello world') throw new Error('normalize-space');
        if (str('translate("bar", "abc", "ABC")') !== 'BAr') throw new Error('translate');
        if (str('translate("--aaa--", "abc-", "ABC")') !== 'AAA') throw new Error('translate delete');

        // Boolean functions + lang()
        if (!bool('not(false())')) throw new Error('not');
        if (!bool('boolean("x")') || bool('boolean("")')) throw new Error('boolean');
        if (!bool('lang("en")', document.getElementById('nums'))) throw new Error('lang en');
        if (!bool('lang("EN-us")', document.getElementById('nums'))) throw new Error('lang EN-us');
        if (bool('lang("de")', document.getElementById('nums'))) throw new Error('lang de');
        if (!bool('lang("fr")', document.getElementById('p1'))) throw new Error('lang fr');

        // Number functions: number, sum, floor, ceiling, round
        if (!Number.isNaN(num('number("+5")'))) throw new Error('number rejects +');
        if (num('number(" -3.5 ")') !== -3.5) throw new Error('number trim');
        if (num('sum(//item)') !== 60) throw new Error('sum');
        if (num('floor(2.9)') !== 2 || num('floor(-2.1)') !== -3) throw new Error('floor');
        if (num('ceiling(2.1)') !== 3 || num('ceiling(-2.9)') !== -2) throw new Error('ceiling');
        if (num('round(1.5)') !== 2) throw new Error('round 1.5');
        if (num('round(-1.5)') !== -1) throw new Error('round -1.5');
        if (!Object.is(num('round(-0.5)'), -0)) throw new Error('round -0.5');

        'ok';
        "#,
    );
    assert_eq!(out, "ok");
}

#[test]
fn xpath_resolver_errors_limits_and_subdocuments() {
    let html = r#"<!DOCTYPE html>
    <html><body>
        <svg id="icon" viewBox="0 0 10 10"><circle id="c1" r="4"></circle></svg>
    </body></html>"#;

    let out = run_js(
        html,
        r#"
        // 1. Namespace resolver as function & as object with lookupNamespaceURI & createNSResolver
        const fnRes = (p) => p === 'svg' ? 'http://www.w3.org/2000/svg' : null;
        const c1 = document.evaluate('//svg:circle', document, fnRes, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        if (!c1 || c1.id !== 'c1') throw new Error('fn resolver');

        const objRes = { lookupNamespaceURI(p) { return p === 's' ? 'http://www.w3.org/2000/svg' : null; } };
        const c2 = document.evaluate('//s:*[@r="4"]', document, objRes, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        if (c2 !== c1) throw new Error('obj resolver');

        // Unresolvable prefix -> DOMException NamespaceError
        let nsErr = false;
        try {
            document.evaluate('//unknown:foo', document, fnRes, XPathResult.ANY_TYPE, null);
        } catch (e) {
            nsErr = (e instanceof DOMException) && e.name === 'NamespaceError';
        }
        if (!nsErr) throw new Error('expected NamespaceError');

        // Invalid syntax -> DOMException SyntaxError (including compile-time function/arity validation
        // even inside short-circuited branches, unmatched predicates, or createExpression)
        for (const bad of [
            '', '//div[', '//div/', '$var', '1 + * 2', 'unknownfn()',
            'false() and unknownfn()', 'true() or count()', '//missing[unknownfn()]',
            'concat("only-one")', 'true(1)', 'substring("a")', 'substring("a", 1, 2, 3)',
        ]) {
            let synErr = false;
            try {
                document.createExpression(bad, null);
            } catch (e) {
                synErr = (e instanceof DOMException) && e.name === 'SyntaxError';
            }
            if (!synErr) throw new Error('expected compile-time SyntaxError for: ' + bad);
        }

        // Principal node type on non-attribute axes & relational node-set vs boolean comparisons
        const cmpDoc = new DOMParser().parseFromString('<p id="p">0</p>', 'text/html');
        if (cmpDoc.evaluate('count(//@id/self::id)', cmpDoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 0)
            throw new Error('self::id must not match attribute node');
        if (cmpDoc.evaluate('count(//@id/self::*)', cmpDoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 0)
            throw new Error('self::* must not match attribute node');
        if (cmpDoc.evaluate('count(//@id/ancestor-or-self::id)', cmpDoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 0)
            throw new Error('ancestor-or-self::id must not match attribute node');
        if (!cmpDoc.evaluate('//p < true()', cmpDoc, null, XPathResult.BOOLEAN_TYPE, null).booleanValue)
            throw new Error('//p < true() must be true (0 < 1)');
        if (!cmpDoc.evaluate('true() > //p', cmpDoc, null, XPathResult.BOOLEAN_TYPE, null).booleanValue)
            throw new Error('true() > //p must be true (1 > 0)');
        if (cmpDoc.evaluate('//p > true()', cmpDoc, null, XPathResult.BOOLEAN_TYPE, null).booleanValue)
            throw new Error('//p > true() must be false (0 > 1)');
        if (!cmpDoc.evaluate('//p = true()', cmpDoc, null, XPathResult.BOOLEAN_TYPE, null).booleanValue)
            throw new Error('//p = true() must still convert node-set to boolean for =');

        // Deeply nested expression (parens AND flat binary/union chains) hits depth limit cleanly
        for (const deep of [
            '('.repeat(300) + '1' + ')'.repeat(300),
            Array(300).fill('1').join(' + '),
            Array(300).fill('//div').join(' | '),
            Array(300).fill('true()').join(' or '),
        ]) {
            let depthErr = false;
            try {
                document.evaluate(deep, document, null, XPathResult.ANY_TYPE, null);
            } catch (e) {
                depthErr = (e instanceof DOMException && e.name === 'SyntaxError') || (e instanceof RangeError);
            }
            if (!depthErr) throw new Error('expected depth limit error for: ' + deep.slice(0, 20));
        }

        // 2. DOMParser sub-document
        const parsed = new DOMParser().parseFromString('<div id="p"><span>from-parser</span></div>', 'text/html');
        const pSpan = parsed.evaluate('//span', parsed, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        if (!pSpan || pSpan.textContent !== 'from-parser') throw new Error('DOMParser evaluate');

        // 3. createHTMLDocument sub-document
        const hdoc = document.implementation.createHTMLDocument('sub');
        const btn = hdoc.createElement('button');
        btn.textContent = 'Click';
        hdoc.body.appendChild(btn);
        const foundBtn = hdoc.evaluate('//button', hdoc, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        if (foundBtn !== btn) throw new Error('createHTMLDocument evaluate');

        // 4. createDocument (XML) + createNSResolver + namespaced attributes matched by URI (not literal prefix)
        const xdoc = document.implementation.createDocument('http://example.com/ns', 'ex:root', null);
        xdoc.documentElement.setAttribute('xmlns:a', 'urn:example');
        xdoc.documentElement.setAttribute('id', 'r1');
        const child = xdoc.createElementNS('http://example.com/ns', 'ex:item');
        child.setAttribute('a:id', '42');
        child.textContent = 'xml-val';
        xdoc.documentElement.appendChild(child);
        // XPath 1.0 §5.3: xmlns / xmlns:* declarations must NOT appear on the attribute axis
        if (xdoc.evaluate('count(/*/@*)', xdoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 1)
            throw new Error('xmlns declarations must be excluded from @*');
        const nsr = xdoc.createNSResolver(xdoc.documentElement);
        if (nsr.lookupNamespaceURI('ex') !== 'http://example.com/ns') throw new Error('createNSResolver');
        const xItem = xdoc.evaluate('/ex:root/ex:item', xdoc, nsr, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        if (xItem !== child) throw new Error('XML createDocument evaluate');

        const attrRes = (p) => {
            if (p === 'ex') return 'http://example.com/ns';
            if (p === 'b') return 'urn:example';
            if (p === 'a') return 'urn:different';
            return null;
        };
        // @b:id and @b:* must match a:id because both resolve to urn:example
        if (xdoc.evaluate('string(/ex:root/ex:item/@b:id)', xdoc, attrRes, XPathResult.STRING_TYPE, null).stringValue !== '42')
            throw new Error('prefixed attr should match by URI');
        if (xdoc.evaluate('count(/ex:root/ex:item/@b:*)', xdoc, attrRes, XPathResult.NUMBER_TYPE, null).numberValue !== 1)
            throw new Error('prefix wildcard attr should match by URI');
        if (xdoc.evaluate('namespace-uri(/ex:root/ex:item/@b:id)', xdoc, attrRes, XPathResult.STRING_TYPE, null).stringValue !== 'urn:example')
            throw new Error('namespace-uri() on prefixed attr');
        // @a:id and @a:* must NOT match because resolver maps 'a' to urn:different
        if (xdoc.evaluate('count(/ex:root/ex:item/@a:id)', xdoc, attrRes, XPathResult.NUMBER_TYPE, null).numberValue !== 0)
            throw new Error('same prefix with different URI must not match');
        if (xdoc.evaluate('count(/ex:root/ex:item/@a:*)', xdoc, attrRes, XPathResult.NUMBER_TYPE, null).numberValue !== 0)
            throw new Error('same prefix wildcard with different URI must not match');

        // 5. XML document with XHTML-namespace elements must NOT use HTML unprefixed matching
        const xhtmlDoc = document.implementation.createDocument('http://www.w3.org/1999/xhtml', 'html', null);
        if (xhtmlDoc.evaluate('count(/html)', xhtmlDoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 0)
            throw new Error('XML doc with XHTML element must not match unprefixed /html');
        const xhtmlRes = (p) => p === 'x' ? 'http://www.w3.org/1999/xhtml' : null;
        if (xhtmlDoc.evaluate('count(/x:html)', xhtmlDoc, xhtmlRes, XPathResult.NUMBER_TYPE, null).numberValue !== 1)
            throw new Error('XML doc with XHTML element must match prefixed /x:html');

        // 6. Adjacent DOM Text nodes coalesce into a single logical XPath text node
        const tdoc = document.implementation.createHTMLDocument('text');
        const p = tdoc.createElement('p');
        const t1 = tdoc.createTextNode('hello');
        const t2 = tdoc.createTextNode('world');
        const sp = tdoc.createElement('span');
        sp.textContent = 'mid';
        const t3 = tdoc.createTextNode('tail');
        p.appendChild(t1);
        p.appendChild(t2);
        p.appendChild(sp);
        p.appendChild(t3);
        const emptyP = tdoc.createElement('div');
        emptyP.appendChild(tdoc.createTextNode(''));
        tdoc.body.appendChild(p);
        tdoc.body.appendChild(emptyP);

        if (tdoc.evaluate('count(//p/text())', tdoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 2)
            throw new Error('adjacent text nodes must coalesce into 1');
        if (tdoc.evaluate('string(//p/text())', tdoc, null, XPathResult.STRING_TYPE, null).stringValue !== 'helloworld')
            throw new Error('string(//p/text()) must concatenate adjacent text nodes');
        const matched = tdoc.evaluate('//p/text()[.="helloworld"]', tdoc, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        if (matched !== t1) throw new Error('coalesced text predicate must return first text node');
        if (tdoc.evaluate('string(//p/text()[2])', tdoc, null, XPathResult.STRING_TYPE, null).stringValue !== 'tail')
            throw new Error('second logical text node must be tail');
        const nextSib = tdoc.evaluate('following-sibling::node()[1]', t1, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
        if (nextSib !== sp) throw new Error('following-sibling of coalesced text must skip continuation text');
        if (tdoc.evaluate('string(.)', t2, null, XPathResult.STRING_TYPE, null).stringValue !== 'helloworld')
            throw new Error('string(.) on continuation text node must yield full run');
        if (tdoc.evaluate('count(//div/text())', tdoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 0)
            throw new Error('empty text node must not be exposed as XPath text node');

        // 7. Connected blank iframe contentDocument preserves HTML classification
        const ifr = document.createElement('iframe');
        document.body.appendChild(ifr);
        const idoc = ifr.contentDocument;
        if (!idoc) throw new Error('expected iframe contentDocument');
        if (idoc.evaluate('count(/html)', idoc, null, XPathResult.NUMBER_TYPE, null).numberValue !== 1)
            throw new Error('blank iframe contentDocument must classify as HTML for unprefixed /html');

        // 8. Creating detached elements or mutating an unrelated document must NOT invalidate an iterator
        const iterDoc = document.implementation.createHTMLDocument('iter');
        const li1 = iterDoc.createElement('li');
        const li2 = iterDoc.createElement('li');
        iterDoc.body.appendChild(li1);
        iterDoc.body.appendChild(li2);
        const it = iterDoc.evaluate('//li', iterDoc, null, XPathResult.ORDERED_NODE_ITERATOR_TYPE, null);
        if (it.iterateNext() !== li1) throw new Error('first li');
        // Allocate detached elements & mutate them + mutate unrelated document
        const detached = document.createElement('div');
        detached.setAttribute('data-x', '1');
        detached.appendChild(document.createTextNode('detached'));
        const otherDoc = document.implementation.createDocument(null, 'other', null);
        otherDoc.documentElement.appendChild(otherDoc.createElement('child'));
        if (it.invalidIteratorState) throw new Error('unrelated mutations must not invalidate iterator');
        if (it.iterateNext() !== li2) throw new Error('second li after unrelated mutations');
        // Mutating iterDoc itself MUST still invalidate
        iterDoc.body.setAttribute('data-mut', 'yes');
        if (!it.invalidIteratorState) throw new Error('mutating queried document must invalidate iterator');
        let threwInvalid = false;
        try { it.iterateNext(); } catch (e) { threwInvalid = (e instanceof DOMException) && e.name === 'InvalidStateError'; }
        if (!threwInvalid) throw new Error('expected InvalidStateError after queried doc mutation');

        'ok';
        "#,
    );
    assert_eq!(out, "ok");
}
