use crate::{NodeKind, parse_html};

// Chrome 159: the observable mode and DocumentType fields must agree even
// when the declaration is malformed. Some cases intentionally end at EOF.
#[test]
fn doctype_states_match_chrome_159() {
    let mut differences = Vec::new();
    let mut check = |source: &str, mode: &str, ids: Option<(&str, &str, &str)>| {
        let doc = parse_html(source);
        let actual_mode = doc.compat_mode(doc.root(), "text/html").as_str();
        let actual_ids: Vec<_> = doc
            .children(doc.root())
            .into_iter()
            .filter_map(|id| match &doc.nodes[id.0].kind {
                NodeKind::Doctype(dt) => Some((
                    dt.name.as_str(),
                    dt.public_id.as_str(),
                    dt.system_id.as_str(),
                )),
                _ => None,
            })
            .collect();
        if mode != actual_mode || ids.as_slice() != actual_ids {
            differences.push(format!(
                "{source:?}: expected {mode} {ids:?}, got {actual_mode} {actual_ids:?}"
            ));
        }
    };
    for source in [
        "<!doctype html><p>a",
        "<!doctype html PUBLIC \"\"><p>a",
        "<!doctype\thtml><p>a",
        "<!doctype html\n><p>a",
        "<!doctype HTML><p>a",
        "<!doctypehtml><p>a",
        "<!doctype html PUBLIC\"\"><p>a",
        "<!doctype hTmL><p>a",
        "<!----><!doctype html>",
        "<!----><!doctypehtml>",
    ] {
        check(source, "CSS1Compat", Some(("html", "", "")));
    }
    for source in ["<!doctype ><p>a", "<!doctype"] {
        check(source, "BackCompat", Some(("", "", "")));
    }
    check("<!doctype<p>a", "BackCompat", Some(("<p", "", "")));
    check("<!doctype html<p>a", "BackCompat", Some(("html<p", "", "")));
    for source in [
        "<!DOCTYPE html PUBLIC><p>a",
        "<!doctype html SYSTEM><p>a",
        "<!doctype html foo><p>a",
        "<!doctype html PUBLICx><p>a",
        "<!doctype html PUBLI><p>a",
        "<!doctype html SYSTEMx><p>a",
        "<!doctype html PUBLIC<p>a",
        "<!doctype html PUBLIC bar><p>a",
        "<!doctype html SYSTEM bar><p>a",
        "<!doctype html public><p>a",
        "<!doctype html ",
        "<!doctype html",
    ] {
        check(source, "BackCompat", Some(("html", "", "")));
    }
    for source in [
        "<!doctype html PUBLIC \"x\"><p>a",
        "<!doctype html PUBLIC\"x\"><p>a",
        "<!doctype html PUBLIC 'x'><p>a",
        "<!doctype html PUBLIC \"x\" ><p>a",
        "<!doctype html\tpublic\t'x'><p>a",
    ] {
        check(source, "CSS1Compat", Some(("html", "x", "")));
    }
    check(
        "<!doctype html SYSTEM \"about:legacy-compat\"><p>a",
        "CSS1Compat",
        Some(("html", "", "about:legacy-compat")),
    );
    for source in [
        "<!doctype html PUBLIC \"x\" \"y\"><p>a",
        "<!doctype html PUBLIC \"x\"\"y\"><p>a",
        "<!doctype html PUBLIC 'x''y'><p>a",
    ] {
        check(source, "CSS1Compat", Some(("html", "x", "y")));
    }
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01//EN\"><p>a",
        "CSS1Compat",
        Some(("html", "-//W3C//DTD HTML 4.01//EN", "")),
    );
    for source in [
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\"><p>a",
        "<!doctype  HTML  PUBLIC  \"-//W3C//DTD HTML 4.01 Transitional//EN\"  ><p>a",
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">",
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"\">",
    ] {
        check(
            source,
            "BackCompat",
            Some(("html", "-//W3C//DTD HTML 4.01 Transitional//EN", "")),
        );
    }
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Frameset//EN\"><p>a",
        "BackCompat",
        Some(("html", "-//W3C//DTD HTML 4.01 Frameset//EN", "")),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Frameset//EN\" \"\"><p>a",
        "BackCompat",
        Some(("html", "-//W3C//DTD HTML 4.01 Frameset//EN", "")),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\"><p>a",
        "CSS1Compat",
        Some((
            "html",
            "-//W3C//DTD XHTML 1.0 Transitional//EN",
            "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd",
        )),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\"><p>a",
        "CSS1Compat",
        Some(("html", "-//W3C//DTD XHTML 1.0 Strict//EN", "")),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Frameset//\"><p>a",
        "BackCompat",
        Some(("html", "-//W3C//DTD HTML 4.01 Frameset//", "")),
    );
    check(
        "<!doctype html PUBLIC \"-//IETF//DTD HTML 2.0//EN\"><p>a",
        "BackCompat",
        Some(("html", "-//IETF//DTD HTML 2.0//EN", "")),
    );
    for source in [
        "<!doctype html PUBLIC \"x\" y><p>a",
        "<!doctype html PUBLIC \"x\" SYSTEM><p>a",
        "<!doctype html PUBLIC \"x\" system \"y\"><p>a",
        "<!doctype html PUBLIC \"x\" PUBLIC \"z\"><p>a",
        "<!doctype html PUBLIC 'x' system><p>a",
        "<!doctype html PUBLIC \"x\" SYSTEM \"y\" \"z\"><p>a",
        "<!doctype html PUBLIC \"x\"SYSTEM \"y\"><p>a",
        "<!doctype html PUBLIC \"x\"\0><p>a",
        "<!doctype html PUBLIC \"x\" \0><p>a",
        "<!doctype html PUBLIC \"x\" SYSTEM \"y\"z><p>a",
        "<!doctype html PUBLIC \"x\" SYSTEM \"y\"><p>a",
        "<!doctype html PUBLIC \"x\"  SYSTEM  \"y\" ><p>a",
        "<!doctype html PUBLIC \"x\" SYS><p>a",
        "<!doctype html PUBLIC \"x\" SYSTE \"y\"><p>a",
        "<!doctype html PUBLIC \"x\" PUBLICX \"y\"><p>a",
        "<!doctype html PUBLIC \"x\"\tSYSTEM \"y\"><p>a",
        "<!doctype html PUBLIC \"x\"\nSYSTEM \"y\"><p>a",
        "<!doctype html PUBLIC \"x\" SYSTEM<p>a",
        "<!doctype html PUBLIC \"x\" SYSTEM ><p>a",
        "<!doctype html PUBLIC \"x\" SYSTEM\"y\"><p>a",
        "<!doctype html PUBLIC \"x\"",
    ] {
        check(source, "BackCompat", Some(("html", "x", "")));
    }
    for source in [
        "<!doctype html SYSTEM \"x\"><p>a",
        "<!doctype html SYSTEM 'x'y><p>a",
        "<!doctype html SYSTEM \"x\"\"y\"><p>a",
    ] {
        check(source, "CSS1Compat", Some(("html", "", "x")));
    }
    check(
        "<!doctype html PUBLIC \"html\"><p>a",
        "BackCompat",
        Some(("html", "html", "")),
    );
    check(
        "<!doctype html PUBLIC \"-//W3O//DTD W3 HTML Strict 3.0//EN//\"><p>a",
        "BackCompat",
        Some(("html", "-//W3O//DTD W3 HTML Strict 3.0//EN//", "")),
    );
    check(
        "<!doctype html PUBLIC \"a ' b\"><p>a",
        "CSS1Compat",
        Some(("html", "a ' b", "")),
    );
    check(
        "<!doctype html PUBLIC \"<p>a",
        "BackCompat",
        Some(("html", "<p", "")),
    );
    check(
        "<!doctype html PUBLIC \"x<p>a",
        "BackCompat",
        Some(("html", "x<p", "")),
    );
    for source in [
        "<!doctype html system 'y'><p>a",
        "<!doctype html SYSTEM \"y\" 'z'><p>a",
        "<!doctype html SYSTEM \"y\" SYSTEM \"z\"><p>a",
    ] {
        check(source, "CSS1Compat", Some(("html", "", "y")));
    }
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD XHTML 1.0 Frameset//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-frameset.dtd\"><p>a",
        "CSS1Compat",
        Some((
            "html",
            "-//W3C//DTD XHTML 1.0 Frameset//EN",
            "http://www.w3.org/TR/xhtml1/DTD/xhtml1-frameset.dtd",
        )),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Frameset//EN\" \"http://www.w3.org/TR/html4/loose.dtd\"><p>a",
        "CSS1Compat",
        Some((
            "html",
            "-//W3C//DTD HTML 4.01 Frameset//EN",
            "http://www.w3.org/TR/html4/loose.dtd",
        )),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\"><p>a",
        "CSS1Compat",
        Some((
            "html",
            "-//W3C//DTD HTML 4.01 Transitional//EN",
            "http://www.w3.org/TR/html4/loose.dtd",
        )),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Frameset//EN\" \"about:legacy-compat\"><p>a",
        "CSS1Compat",
        Some((
            "html",
            "-//W3C//DTD HTML 4.01 Frameset//EN",
            "about:legacy-compat",
        )),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"about:legacy-compat\"><p>a",
        "CSS1Compat",
        Some((
            "html",
            "-//W3C//DTD XHTML 1.0 Transitional//EN",
            "about:legacy-compat",
        )),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 3.2 Final//EN\"><p>a",
        "BackCompat",
        Some(("html", "-//W3C//DTD HTML 3.2 Final//EN", "")),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.0 Frameset//EN\" \"http://www.w3.org/TR/REC-html40/frameset.dtd\"><p>a",
        "BackCompat",
        Some((
            "html",
            "-//W3C//DTD HTML 4.0 Frameset//EN",
            "http://www.w3.org/TR/REC-html40/frameset.dtd",
        )),
    );
    check(
        "<!doctype HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\" SYSTEM \"http://www.w3.org/TR/html4/strict.dtd\"><p>a",
        "BackCompat",
        Some(("html", "-//W3C//DTD HTML 4.01//EN", "")),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \" \">",
        "CSS1Compat",
        Some(("html", "-//W3C//DTD HTML 4.01 Transitional//EN", " ")),
    );
    check(
        "<!doctype html PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"a\">",
        "CSS1Compat",
        Some(("html", "-//W3C//DTD HTML 4.01 Transitional//EN", "a")),
    );
    check(
        "<!doctype html PUBLIC \" html \">",
        "CSS1Compat",
        Some(("html", " html ", "")),
    );
    check(
        "<!doctype html PUBLIC \"html \">",
        "CSS1Compat",
        Some(("html", "html ", "")),
    );
    check(
        "<!doctype html SYSTEM \" http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd \">",
        "CSS1Compat",
        Some((
            "html",
            "",
            " http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd ",
        )),
    );
    check(
        "<!doctype html SYSTEM \"http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd\">",
        "BackCompat",
        Some((
            "html",
            "",
            "http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd",
        )),
    );
    check(
        "<!doctype html PUBLIC \"a\0b\">",
        "CSS1Compat",
        Some(("html", "a�b", "")),
    );
    check("<!doctype HT\0ML>", "BackCompat", Some(("ht�ml", "", "")));
    check(
        "<!doctype html SYSTEM \"abc\"extra",
        "CSS1Compat",
        Some(("html", "", "abc")),
    );
    check(
        "<!doctype html SYSTEM \"abc\"",
        "BackCompat",
        Some(("html", "", "abc")),
    );
    check(
        "<!doctype html PUBLIC \"Aa\r\nBb\" \"C\rD\">",
        "CSS1Compat",
        Some(("html", "Aa\nBb", "C\nD")),
    );
    check(
        "<!doctype html SYSTEM \"a>b\">",
        "BackCompat",
        Some(("html", "", "a")),
    );
    check("<p>t<!doctype html>", "BackCompat", None);
    check(
        "<!doctype foo><!doctype html>",
        "BackCompat",
        Some(("foo", "", "")),
    );
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
