// Off-line data generator, invoked by calendar_tables.ps1. Query public
// calendar fields only. No Intl implementation is linked into Ferrum.
// The table format and the boundary checks are in calendar.rs.
import assert from "node:assert/strict";

const ms = 86400000;
function observations(calendar, first, last, start) {
    const format = new Intl.DateTimeFormat("en-u-nu-latn", {
        calendar, timeZone: "UTC", year: "numeric", month: "numeric", day: "numeric",
    });
    assert.equal(format.resolvedOptions().calendar, calendar);
    function at(date) {
        const fields = Object.fromEntries(format.formatToParts(date * ms)
            .map(({ type, value }) => [type, value]));
        return {
            year: Number(fields.relatedYear || fields.year),
            month: parseInt(fields.month, 10),
            leap: fields.month.endsWith("bis"),
            day: Number(fields.day),
        };
    }
    let date = Date.parse(start) / ms;
    while (at(date).year < first) date++;
    const result = [];
    for (let y = first; y <= last; y++) {
        const year = { year: y, epoch: date, lengths: [], leap: 0 };
        for (let i = 1; i <= 13; i++) {
            const value = at(date);
            if (i === 13 && value.year === y + 1) break;
            assert.equal(value.year, y);
            assert.equal(value.day, 1);
            if (value.leap) {
                assert.equal(year.leap, 0);
                year.leap = i;
            }
            assert.equal(value.month, year.leap ? i - 1 : i);
            const length = at(date + 29).day === 1 ? 29 : 30;
            year.lengths.push(length);
            date += length;
        }
        if (!year.leap) year.lengths.push(0);
        assert.equal(year.lengths.length, 13);
        result.push(year);
    }
    assert.equal(at(date).year, last + 1);
    assert.equal(at(date).day, 1);
    return result;
}
console.log(JSON.stringify({
    initial: observations("chinese", 1899, 1900, "1899-01-01"),
    umalqura: observations("islamic-umalqura", 1300, 1600, "1882-01-01"),
}));
