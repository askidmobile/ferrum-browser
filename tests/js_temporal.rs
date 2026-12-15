//! End-to-end tests use the same realm and built-ins as a loaded page.
use ferrum_html::parse_html;
use ferrum_js::JsRuntime;
use ferrum_net::{HttpClient, Url};
fn run(code: &str) -> String {
    let mut rt = JsRuntime::new(
        parse_html("<body>"),
        Url::parse("https://example.test/").unwrap(),
        HttpClient::new(),
    );
    let value = rt
        .eval_script(code)
        .unwrap_or_else(|e| panic!("{e}\n{code}"));
    rt.val_to_string(&value)
}
#[test]
fn exact_negative_instants_and_extended_years() {
    assert_eq!(
        run(r#"
        const instant = Temporal.Instant.from('1969-12-31T23:59:59.999999999Z');
        const epoch = new Date(0).toTemporalInstant();
        const nl = new Temporal.Instant(8640000000000000000000n);
        [instant.epochNanoseconds,instant.epochMilliseconds,
            instant.add({nanoseconds:1}).equals(epoch),epoch.since(instant).toString(),
            nl.toJSON(),instant.round('microsecond').toJSON()].join('|')
    "#),
        "-1|-1|true|PT0.000000001S|+275760-09-13T00:00:00Z|1970-01-01T00:00:00Z"
    );
}
#[test]
fn local_days_and_elapsed_hours_across_transitions() {
    assert_eq!(
        run(r#"
        const local=Temporal.ZonedDateTime.from("2024-03-09T12:00-05:00[America/New_York]");
        const noon=local.add({days:1});
        const next=local.getTimeZoneTransition("next");
        const repeat=Temporal.PlainDateTime.from("2024-11-03T01:30");
        const pick=disambiguation=>repeat.toZonedDateTime("America/New_York",{disambiguation});
        [noon.hour,local.add("PT24H").hour,noon.hoursInDay,noon.since(local).toJSON(),
            noon.since(local,{largestUnit:'day'}).toJSON(),next.toInstant().toString(),
            pick('later').since(pick('earlier')).toString()].join('|')
    "#),
        "12|13|23|PT23H|P1D|2024-03-10T07:00:00Z|PT1H"
    );
}
#[test]
fn calendar_overflow_and_month_codes() {
    assert_eq!(
        run(r#"
        const feb=Temporal.PlainDate.from("2024-01-31").add({months:1});
        const next=feb.add({years:1});
        const hebrew=Temporal.PlainDate.from({calendar:"hebrew",year:5784,monthCode:"M05L",day:1});
        let err;
        try{feb.add({years:1},{overflow:'reject'})}catch(e){err=e.name}
        [feb.toString(),next.toString(),err,hebrew.month,hebrew.with({year:5783}).monthCode,
          Temporal.PlainDate.from("2021-01-01").weekOfYear,Temporal.PlainDate.from("2021-01-01").yearOfWeek].join('|')
    "#),
        "2024-02-29|2025-02-28|RangeError|6|M06|53|2020"
    );
}
#[test]
fn invalid_and_ambiguous_strings_fail_without_fallback() {
    assert_eq!(
        run(r#"
        function failed(fn){try{fn();return ''}catch(e){return e.name}}
        [()=>Temporal.Instant.from("2024-01-01T00:00"),()=>Temporal.PlainTime.from("12-14"),
         ()=>Temporal.PlainDate.from("2023-02-29"),()=>Temporal.Instant.from("1970-01-01T00Z[!x=test]"),
         ()=>new Temporal.Instant(0),()=>new Temporal.Instant(8640000000000000000001n),
         ()=>Temporal.ZonedDateTime.from("2024-03-10T02:30[America/New_York]",{disambiguation:'reject'}),
         ()=>Temporal.Duration.from({hours:1,minutes:-10})].map(failed).join()
    "#),
        "RangeError,RangeError,RangeError,RangeError,TypeError,RangeError,RangeError,RangeError"
    );
}

#[test]
fn plain_values_keep_their_calendar_fields_in_intl_ranges() {
    assert_eq!(
        run(r#"
        let reads=0;
        const f = new Intl.DateTimeFormat("en-US", {
          timeZone:"Pacific/Apia", get day() { reads++; return "numeric" },
          month:"long", year:"numeric"
        });
        const date = new Temporal.PlainDate(2011,12,30); // skipped locally
        const parts = f.formatRangeToParts(date, date.add({days:1}));
        let err, calls=0;
        try {
            f.formatRange({valueOf(){calls++;return NaN}},date)
        } catch(e) {err=e.name}
        [f.format(date), f.formatToParts(date).find(x=>x.type==="day").value,
            parts.filter(x=>x.type==="day").map(x=>x.source+"="+x.value).join(","),
            reads,calls,err].join("|")
    "#),
        "December 30, 2011|30|startRange=30,endRange=31|1|1|TypeError"
    );
}
#[test]
fn missing_and_repeated_wall_times_preserve_duration_direction() {
    assert_eq!(
        run(r#"
        const from = s => Temporal.ZonedDateTime.from(s);
        const a = from("2000-05-02T02:00-07:00[America/Vancouver]");
        const b = from("2000-04-02T03:00-07:00[America/Vancouver]");
        const c = from("2010-03-04T23:10:00+08:00[Antarctica/Casey]");
        const d = Temporal.Duration.from("PT13H").round({
            smallestUnit:"hour", roundingIncrement:12, largestUnit:"year",
            roundingMode:"ceil",relativeTo:from("2024-03-10T00:00[America/New_York]")
        });
        [a.until(b,{largestUnit:"month"}), c.round({smallestUnit:"day", roundingMode:"floor"}).equals(c.startOfDay()),
            c.round("day").toInstant(), d].map(v=>v.toString()).join("|")
    "#),
        "-P29DT23H|true|2010-03-04T13:00:00Z|P1DT12H"
    );
}
#[test]
fn intercalary_months_and_japanese_calendar_reform() {
    assert_eq!(
        run(r#"
        const date=Temporal.PlainDate.from;
        const leap=date({calendar:"hebrew",year:5784,monthCode:"M05L",day:30});
        const next=leap.with({year:5785});
        const before=new Temporal.PlainDate(1872,12,31,"japanese");
        const after=before.add({days:1});
        [leap.until(next,{largestUnit:"year"}).toString(), before.era,after.era,after.eraYear,
         date({calendar:"islamic-umalqura",year:1390,month:1,day:1}).daysInMonth,
         Temporal.PlainMonthDay.from({calendar:"chinese",monthCode:"M11L",day:29}).toString().slice(0,4),
         Temporal.PlainMonthDay.from({calendar:"chinese",monthCode:"M11L",day:30}).monthCode
        ].join("|")
    "#),
        "P12M29D|ce|meiji|6|29|2034|M11"
    );
}

#[test]
fn digital_duration_uses_one_sign_and_exact_fractional_digits() {
    assert_eq!(
        run(r#"
        const df=new Intl.DurationFormat("en",{style:"digital",fractionalDigits:6});
        const d=Temporal.Duration.from("-PT2M3.456789999S");
        const original = df.format(d);
        Object.defineProperty(Temporal.Duration.prototype,"minutes",{get(){throw 1}});
        const parts=df.formatToParts(d);
        [original,parts.map(p=>p.value).join(""),
            parts.filter(p=>p.type==="fraction")[0].unit,
            d.toLocaleString("en",{style:"digital",fractionalDigits:3}),
            df.format("PT0.0000009S")].join("|")
    "#),
        "-0:02:03.456789|-0:02:03.456789|second|-0:02:03.456|0:00:00.000000"
    );
}
#[test]
fn duration_units_are_localized_and_validate_consistent_signs() {
    assert_eq!(
        run(r#"
        const f = new Intl.DurationFormat("ru-RU",{style:"long"});
        let errors=[];
        for(const v of [{},{hours:1,minutes:-1},{seconds:0.1}]){
            try{f.format(v)}catch(e){errors.push(e.name)}
        }
        const units=f.formatToParts({hours:1,minutes:2,seconds:5})
          .filter(p=>p.type==="unit").map(p=>p.value).join(",");
        [units,errors.join(",")].join("|")
    "#),
        "час,минуты,секунд|TypeError,RangeError,RangeError"
    );
}
