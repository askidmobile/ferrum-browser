//! Default HTML5 User-Agent Stylesheet for Ferrum Browser.

pub const USER_AGENT_CSS: &str = r#"
head, title, meta, link, style, script, noscript, noframes, template, [hidden], input[type="hidden"] {
    display: none;
}

html {
    display: block;
    color: light-dark(#18181b, #eeeeee);
    background-color: light-dark(#ffffff, #1e1e1e);
    font-family: "Segoe UI", Arial, sans-serif;
    font-size: 16px;
    line-height: 1.5;
}

body {
    display: block;
    margin: 8px;
}

article, aside, details, figcaption, figure, footer, header, hgroup, main, nav, section,
div, form, fieldset, address, center {
    display: block;
}
center {
    text-align: center;
}
center > table {
    margin-left: auto;
    margin-right: auto;
}

h1 { display: block; font-size: 2em; font-weight: 700; margin: 0.67em 0; line-height: 1.25; }
h2 { display: block; font-size: 1.5em; font-weight: 700; margin: 0.75em 0; line-height: 1.3; }
h3 { display: block; font-size: 1.17em; font-weight: 700; margin: 0.83em 0; line-height: 1.35; }
h4 { display: block; font-size: 1em; font-weight: 700; margin: 1em 0; }
h5 { display: block; font-size: 0.83em; font-weight: 700; margin: 1.2em 0; }
h6 { display: block; font-size: 0.75em; font-weight: 700; margin: 1.4em 0; }

p { display: block; margin: 0.85em 0; }
blockquote {
    display: block;
    margin: 1em 0;
    padding-left: 14px;
    border-left: 3px solid #cbd5e1;
    color: #475569;
}

ul, ol {
    display: block;
    margin: 0.85em 0;
    padding-left: 28px;
}
ul { list-style-type: disc; }
ol { list-style-type: decimal; }
li { display: list-item; margin: 0.2em 0; }

dl { display: block; margin: 0.85em 0; }
dt { display: block; font-weight: 700; }
dd { display: block; margin-left: 24px; }

pre {
    display: block;
    font-family: Consolas, "Courier New", monospace;
    white-space: pre;
    margin: 0.85em 0;
    padding: 10px 12px;
    background-color: #f4f4f5;
    border-radius: 6px;
}

code, kbd, samp, tt {
    font-family: Consolas, "Courier New", monospace;
    font-size: 0.92em;
}

hr {
    display: block;
    height: 1px;
    margin: 12px 0;
    border: none;
    background-color: #e2e8f0;
}

a {
    color: light-dark(#2563eb, #8ab4f8);
    text-decoration: underline;
    cursor: pointer;
}

b, strong { font-weight: 700; }
i, em, cite, dfn, var { font-style: italic; }
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
mark { background-color: #fef08a; color: #18181b; }
small, sub, sup { font-size: 0.82em; }

table {
    display: table;
    border-spacing: 2px;
    text-align: left;
}
thead, tbody, tfoot { display: table-row-group; }
tr { display: table-row; }
th, td {
    display: table-cell;
    padding: 1px;
}
th {
    font-weight: 700;
    text-align: center;
}

img, svg, canvas {
    display: inline-block;
}

button, input, select, textarea {
    display: inline-block;
    font-family: "Segoe UI", Arial, sans-serif;
    font-size: 14px;
    color: #18181b;
    background-color: #ffffff;
    border: 1px solid #cbd5e1;
    border-radius: 5px;
    padding: 5px 10px;
    box-sizing: border-box;
}

button, input[type="submit"], input[type="button"], input[type="reset"] {
    background-color: #f1f5f9;
    cursor: pointer;
}

input[type="radio"], input[type="checkbox"] {
    width: 13px;
    height: 13px;
    padding: 0;
    margin: 3px;
    border: 1px solid #64748b;
    background-color: #ffffff;
}
input[type="radio"] {
    border-radius: 50%;
}
input[type="checkbox"] {
    border-radius: 3px;
}
"#;
