//! Default HTML5 User-Agent Stylesheet for Ferrum Browser.

pub const USER_AGENT_CSS: &str = r#"
slot { display: contents; }
area, base, basefont, datalist, head, link, meta, noembed, noframes, param, rp,
script, style, template, title, noscript, [hidden], input[type="hidden"] {
    display: none;
}

dialog:not([open]), [popover]:not(:popover-open) {
    display: none;
}
dialog {
    display: block;
    position: absolute;
    inset-inline-start: 0px;
    inset-inline-end: 0px;
    width: fit-content;
    height: fit-content;
    margin: auto;
    border: 2px solid #cbd5e1;
    padding: 1em;
    background-color: light-dark(#ffffff, #202124);
    color: light-dark(#18181b, #eeeeee);
}
dialog:modal {
    position: fixed;
    overflow: auto;
    inset-block-start: 0px;
    inset-block-end: 0px;
    max-width: calc(100% - 6px - 2em);
    max-height: calc(100% - 6px - 2em);
}

html {
    display: block;
    color: light-dark(#18181b, #eeeeee);
    font-family: "Segoe UI", Arial, sans-serif;
    font-size: 16px;
    line-height: normal;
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

h1 { display: block; font-size: 2em; font-weight: 700; margin: 0.67em 0; }
h2 { display: block; font-size: 1.5em; font-weight: 700; margin: 0.83em 0; }
h3 { display: block; font-size: 1.17em; font-weight: 700; margin: 1em 0; }
h4 { display: block; font-size: 1em; font-weight: 700; margin: 1.33em 0; }
h5 { display: block; font-size: 0.83em; font-weight: 700; margin: 1.67em 0; }
h6 { display: block; font-size: 0.67em; font-weight: 700; margin: 2.33em 0; }

p { display: block; margin: 1em 0; }
blockquote, figure { display: block; margin: 1em 40px; }

ul, ol, menu {
    display: block;
    margin: 1em 0;
    padding-inline-start: 40px;
}
ul, menu { list-style-type: disc; }
ol { list-style-type: decimal; }
li { display: list-item; }
ul ul, ul ol, ol ul, ol ol { margin-top: 0; margin-bottom: 0; }

dl { display: block; margin: 1em 0; }
dt { display: block; }
dd { display: block; margin-inline-start: 40px; }

pre {
    display: block;
    font-family: Consolas, "Courier New", monospace;
    white-space: pre;
    margin: 1em 0;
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
bdi { unicode-bidi: isolate; }
bdo { unicode-bidi: bidi-override; }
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
thead { display: table-header-group; vertical-align: middle; }
tbody { display: table-row-group; vertical-align: middle; }
tfoot { display: table-footer-group; vertical-align: middle; }
caption { display: table-caption; text-align: center; }
colgroup { display: table-column-group; }
col { display: table-column; }
tr { display: table-row; vertical-align: inherit; }
th, td {
    display: table-cell;
    vertical-align: inherit;
    padding: 1px;
}
th {
    font-weight: 700;
    text-align: center;
}

img, svg, canvas, video, audio[controls] {
    display: inline-block;
}
audio:not([controls]), source, track {
    display: none;
}
video {
    object-fit: contain;
}
video[controls], audio[controls] {
    cursor: pointer;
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

input, textarea {
  text-align: start;
}
input::placeholder, textarea::placeholder {
  color: #757575;
}

button, input[type="submit"], input[type="button"], input[type="reset"] {
    background-color: #f1f5f9;
    text-align: center;
    cursor: pointer;
}

input[type="radio"], input[type="checkbox"] {
    width: 13px;
    height: 13px;
    padding: 0;
    margin: 3px;
    border: none;
    background-color: transparent;
}
input[type="radio"] {
    border-radius: 50%;
}
input[type="checkbox"] {
    border-radius: 3px;
}
input[type="image"] {
    padding: 0;
    border: none;
    border-radius: 0;
    background-color: transparent;
    cursor: pointer;
}
input[type="range"] {
    padding: 0;
    border: none;
    border-radius: 0;
    background-color: transparent;
    cursor: pointer;
}
select {
    padding: 0;
    cursor: pointer;
}
"#;
