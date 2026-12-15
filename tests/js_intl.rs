//! User-visible price, plural, list and time formatting in an isolated page.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};

fn runtime() -> JsRuntime {
    JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://app.example/").unwrap(),
        HttpClient::new(),
    )
}
fn eval(rt: &mut JsRuntime, code: &str) -> String {
    let v = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("{e} in {code}"));
    rt.val_to_string(&v)
}
fn check(code: &str, expected: &str) {
    assert_eq!(eval(&mut runtime(), code), expected, "{code}");
}
#[test]
fn decimal_digits_round_after_exact_binary_conversion() {
    check(
        r#"
        [(2.5).toFixed(0),(-2.5).toFixed(0),(1.005).toFixed(2),(2.55).toFixed(1),
        (99.5).toPrecision(2),(1e21).toFixed(4),(-0).toPrecision(4),
        (1e-6).toPrecision(3),(5e-324).toExponential(2),(2.5).toExponential(0),
        (1.25).toPrecision(2),(1).toFixed(100).length].join('|')
    "#,
        "3|-3|1.00|2.5|1.0e+2|1e+21|0.000|0.00000100|4.94e-324|3e+0|1.3|102",
    );
}
#[test]
fn russian_currency_and_bound_formatter_survive_collection() {
    let mut rt = runtime();
    eval(
        &mut rt,
        r#"
        const currency=new Intl.NumberFormat('ru-RU',{style:'currency',currency:'rub'});
        const price=currency.format;
        let parts=currency.formatToParts(1234567.89);
        currency.resolvedOptions().currency='USD';
    "#,
    );
    rt.collect_garbage();
    assert_eq!(
        eval(
            &mut rt,
            r#"
        [currency.format===price,price(1234567.89),parts.map(p=>p.value).join(''),
        parts.map(p=>p.type).join(),price(1.005)].join('|')
    "#
        ),
        "true|1\u{a0}234\u{a0}567,89\u{a0}₽|1\u{a0}234\u{a0}567,89\u{a0}₽|integer,group,integer,group,integer,decimal,fraction,literal,currency|1,01\u{a0}₽"
    );
    eval(
        &mut rt,
        "var saved = Intl.NumberFormat('en-US',{style:'percent'}).format;",
    );
    rt.collect_garbage();
    assert_eq!(eval(&mut rt, "saved(0.123)"), "12%");
}
#[test]
fn group_sizes_number_systems_and_exact_string_inputs() {
    check(
        r#"
        let a=1234567.89;
        ['en-US','en-IN','de','fr','ar-EG','ja'].map(k=>a.toLocaleString(k)).join('|')
    "#,
        "1,234,567.89|12,34,567.89|1.234.567,89|1\u{202f}234\u{202f}567,89|١٬٢٣٤٬٥٦٧٫٨٩|1,234,567.89",
    );
    check(
        r#"
        let format=Intl.NumberFormat('en',{useGrouping:false}).format;
        [format('100000000000000000000.11'),format(9999999999999999999999n),
         (9007199254740993n).toLocaleString('en-US'),new Intl.NumberFormat('en-u-nu-deva').format(123)].join('|')
    "#,
        "100000000000000000000.11|9999999999999999999999|9,007,199,254,740,993|१२३",
    );
}
#[test]
fn compact_rounding_and_increment_modes() {
    check(
        r#"
        let f=Intl.NumberFormat('ru',{notation:'compact'}).format;
        [999.5,1200,12340,123456789].map(f).join('|')
    "#,
        "1\u{a0}тыс.|1,2\u{a0}тыс.|12\u{a0}тыс.|123\u{a0}млн",
    );
    check(
        r#"
        let f=Intl.NumberFormat('en',{minimumFractionDigits:2,maximumFractionDigits:2,roundingIncrement:5,roundingMode:'halfEven'}).format;
        [1.021,1.025,1.075,99.999,-1.075].map(f).join('|')
    "#,
        "1.00|1.00|1.10|100.00|-1.10",
    );
    check(
        r#"
        [Intl.NumberFormat('en',{notation:'engineering'}).format(12345),
         Intl.NumberFormat('en-US',{style:'currency',currency:'USD',currencySign:'accounting'}).format(-12.5)].join('|')
    "#,
        "12.345E3|($12.50)",
    );
}
#[test]
fn plural_forms_respect_displayed_fraction_and_units() {
    check(
        r#"
        let r=new Intl.PluralRules('ru');
        let e=new Intl.PluralRules('en',{type:'ordinal'});
        [[1,2,5,11,21,101,1.5].map(x=>r.select(x)).join(),
        [1,2,3,4,11,21].map(x=>e.select(x)).join(),
        new Intl.PluralRules('ru',{minimumFractionDigits:1}).select(1)].join('|')
    "#,
        "one,few,many,many,one,one,other|one,two,few,other,other,one|other",
    );
    check(
        r#"
        let f=Intl.NumberFormat('ru',{style:'unit',unit:'meter',unitDisplay:'long'}).format;
        [1,2,5,0.5].map(f).join('|')
    "#,
        "1 метр|2 метра|5 метров|0,5 метра",
    );
}
#[test]
fn relative_time_lists_and_locale_canonicalization() {
    check(
        r#"
        let f=new Intl.RelativeTimeFormat('ru',{numeric:'auto'});
        const list=new Intl.ListFormat('ru');
        [f.format(-1,'day'),f.format(2,'days'),new Intl.RelativeTimeFormat('ru').format(2,'day'),list.format(['чай','кофе','вода']),
        list.formatToParts(['A','B']).map(p=>p.type).join()].join('|')
    "#,
        "вчера|послезавтра|через 2 дня|чай, кофе и вода|element,literal,element",
    );
    check(
        r#"
        Intl.getCanonicalLocales(['ru-ru','RU-RU','en-us-u-nu-latn-ca-gregory','iw','sh']).join()
    "#,
        "ru-RU,en-US-u-ca-gregory-nu-latn,he,sr-Latn",
    );
}
#[test]
fn option_errors_and_illegal_receivers_throw() {
    check(
        r#"
        let result=[];
        for(let f of [()=>Intl.NumberFormat('ru',{style:'currency'}),
          ()=>new Intl.NumberFormat('de',{maximumFractionDigits:-1}),
          ()=>Intl.getCanonicalLocales('en--us'),
          ()=>new Intl.PluralRules().select(3n),
          ()=>Intl.NumberFormat.prototype.formatToParts.call({}),
          ()=>new Intl.RelativeTimeFormat().format(1,'noday'),
          ()=>new Intl.ListFormat().format(['a',2]),
          ()=>new Intl.NumberFormat('en',{currency:'$'})]){
          try{f();result.push('missing')}catch(e){result.push(e.name)}
        }
        result.join()
    "#,
        "TypeError,RangeError,RangeError,TypeError,TypeError,RangeError,TypeError,RangeError",
    );
}

#[test]
fn locale_identity_and_likely_subtags_are_separate_from_private_use() {
    check(
        r#"
        let locale = new Intl.Locale('zh-TW-u-nu-latn-x-u-ca-chinese');
        locale.toString = ()=>"fr";
        let l=new Intl.Locale(locale);
        [l.language,l.region,l.calendar,l.maximize().script,
         l.minimize().region,new Intl.NumberFormat(l).format(NaN),
         new Intl.NumberFormat("en-x-u-nu-arab").format(7),
         new Intl.Locale("hy-SU").region,new Intl.Locale("en-u-fw-sun").getWeekInfo().firstDay,
         new Intl.Locale("ar").getTextInfo().direction,
         new Intl.Locale("ru-RU").getTimeZones().includes("Europe/Moscow")].join("|")
    "#,
        "zh|TW||Hant|TW|非數值|7|AM|7|rtl|true",
    );
}
#[test]
fn date_projection_changes_local_day_but_preserves_original_instant() {
    check(
        r#"
        const d = new Date('2024-01-05T21:05:23.789Z');
        const zone = 'Europe/Moscow';
        const f = new Intl.DateTimeFormat('ru-RU',{timeZone:zone, dateStyle:'full',timeStyle:'long'});
        [d.toLocaleString('ru',{timeZone:zone,month:'long'}),
        d.toLocaleString('ru',{timeZone:zone,day:'numeric',month:'long'}),
        d.toLocaleTimeString('ru',{timeZone:zone,timeStyle:'short'}),
        d.toLocaleDateString('ru',{timeZone:zone}),
        f.formatToParts(d).map(x=>x.value).join('')===f.format(d),
        f.formatToParts(d).find(x=>x.type==='weekday').value,
        d.toISOString()].join('|')
    "#,
        "январь|6 января|00:05|06.01.2024|true|суббота|2024-01-05T21:05:23.789Z",
    );
}
#[test]
fn spring_gap_fall_fold_and_fractional_offsets() {
    check(
        r#"
        let f= new Intl.DateTimeFormat('en-US',{hourCycle:'h23',hour:'2-digit',minute:'2-digit',
            timeZone:'America/New_York'});
        ['2024-03-10T06:59Z','2024-03-10T07:00Z','2024-11-03T05:30Z',
         '2024-11-03T06:30Z'].map(x=>f.format(new Date(x))).concat([
            new Intl.DateTimeFormat('ru',{timeZone:'+0530',timeStyle:'short'}).format(0),
            new Intl.DateTimeFormat('ru',{timeZone:'+0545',timeStyle:'short'}).format(0),
            new Intl.DateTimeFormat("en",{timeZone:"Pacific/Truk"}).resolvedOptions().timeZone
         ]).join('|')
    "#,
        "01:59|03:00|01:30|01:30|05:30|05:45|Pacific/Truk",
    );
}
#[test]
fn date_range_prefix_suffix_and_calendar_parts() {
    check(
        r#"
        let f=new Intl.DateTimeFormat('en-US',{year:'numeric',month:'short',day:'numeric',timeZone:'UTC'});
        let a=Date.UTC(2025,0,5), b=Date.UTC(2025,0,8);
        let p=f.formatRangeToParts(a,b);
        let y=new Intl.DateTimeFormat('en',{calendar:'chinese',timeZone:'UTC'}).formatToParts(Date.UTC(2000,0,1));
        [p.map(x=>x.value).join('')===f.formatRange(a,b),
            p.filter(x=>x.type==='day').map(x=>x.source).join(),
            p.filter(x=>x.type==='month'||x.type==='year').every(x=>x.source==='shared'),
            y.find(x=>x.type==='relatedYear').value,
            y.find(x=>x.type==='month').value,y.find(x=>x.type==='day').value].join('|')
    "#,
        "true|startRange,endRange|true|1999|11|25",
    );
}
#[test]
fn date_invalid_setter_coercion_and_historical_years() {
    check(
        r#"
        let d=new Date(NaN), result=d.setMinutes({valueOf(){d.setTime(0);return 59}});
        let t=Date.parse('-000001-10-10T00:00:00.000Z');
        [Number.isNaN(result),d.getTime(),new Date(t).toISOString(),
            Date.parse(new Date(0).toString()),new Date("invalid").toLocaleString(),
            Date.prototype.toJSON.call({toISOString(){return "user value"}}),
            typeof Date.call({})].join('|')
    "#,
        "true|0|-000001-10-10T00:00:00.000Z|0|Invalid Date|user value|string",
    );
}

#[test]
fn sort_products_and_compare_canonical_locale_forms() {
    check(
        r#"
        const compare = new Intl.Collator('ru', {numeric:true}).compare;
        [['товар 10','товар 2','товар 1'].sort(compare).join(','),
         compare('е\u0308','ё'), 'ё'.localeCompare('е\u0308', 'ru'),
         ['ö','ä','å','z'].sort(new Intl.Collator('sv').compare).join(''),
         new Intl.Collator('de-u-co-phonebk',{sensitivity:'base'}).compare('ö','oe')
        ].join('|')
    "#,
        "товар 1,товар 2,товар 10|0|0|zåäö|0",
    );
    check(
        r#"
        ['I\u0307I'.toLocaleLowerCase('tr'), 'iı'.toLocaleUpperCase('az'),
         'I\u0301'.toLocaleLowerCase('lt'), '\ud800i'.toLocaleUpperCase('tr').charCodeAt(0)
        ].join('|')
    "#,
        "iı|İI|i\u{307}\u{301}|55296",
    );
}

#[test]
fn segment_iterators_use_utf16_offsets_without_changing_the_input() {
    check(
        r#"
        const input = 'а е\u0308 👨‍👩‍👧‍👦\ud800';
        const seg = new Intl.Segmenter('ru').segment(input);
        const a=seg[Symbol.iterator](), b=seg[Symbol.iterator]();
        [seg.containing(3).segment,seg.containing(11).index,seg.containing(5).segment.length,
         seg.containing(16).segment.charCodeAt(0),seg.containing(17)===undefined,
         a.next().value.input===input,b.next().value.index,a.next().value.index,
         [...seg].map(s=>s.segment).join('')===input].join('|')
    "#,
        "е\u{308}|5|11|55296|true|true|0|1|true",
    );
    check(
        r#"
        const words = new Intl.Segmenter('en', {granularity:'word'});
        const sentences = new Intl.Segmenter('ru', {granularity:'sentence'});
        [[...words.segment("I'd pay 3.14 — да!")].filter(s=>s.isWordLike).map(s=>s.segment).join('/'),
        [...sentences.segment('Привет! Как дела?')].map(s=>s.index).join(',')].join('|')
    "#,
        "I'd/pay/3.14/да|0,8",
    );
}

#[test]
fn display_names_have_dialect_field_and_explicit_fallback() {
    check(
        r#"
        function name(type,code,extra) {
          return new Intl.DisplayNames('ru',Object.assign({type},extra)).of(code)
        }
        [name('region','us',{style:'short'}), name('currency','rub'), name('language','en-US'),
         name('language','ru-RU',{languageDisplay:'standard'}),name('dateTimeField','weekOfYear'),
         name('calendar','GREGORY'), name('script','cyrl'), name('region','qx',{fallback:'none'})===undefined,
         name('currency','qqq'), name('language','zzzzzz')].join('|')
    "#,
        "США|российский рубль|американский английский|русский (Россия)|неделя|григорианский календарь|кириллица|true|QQQ|zzzzzz",
    );
}
