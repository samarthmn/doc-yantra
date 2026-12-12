#!/usr/bin/env python3
"""Find what stops each default-styled Office chart from converting.

For every chart-<format>-office-<type> probe, convert it; if it is refused,
remove the construct named in the refusal, convert again, and repeat until it
converts or an unknown refusal stops the chain. Writes chart-blocker-chains.json.

Usage (from the doc-yantra root, after run-failure-list.mjs or
make-probe-files.py has made the files):
  python3 tests/failure-list/find-chart-blockers.py [--pkg office-core/wasm/pkg]
      [--files tmp/failure-list/made] [--out tmp/failure-list/chart-blocker-chains.json]
Scratch files go to tmp/failure-list/.work/ and are removed at the end.
"""
import argparse, json, os, re, shutil, subprocess, zipfile, io
import xml.etree.ElementTree as ET
HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
ARGS = argparse.ArgumentParser(description="Find what stops each default-styled Office chart from converting.")
ARGS.add_argument("--pkg", default=os.path.join(ROOT, "office-core", "wasm", "pkg"), help="built Office engine package")
ARGS.add_argument("--files", default=os.path.join(ROOT, "tmp", "failure-list", "made"), help="folder made by make-probe-files.py")
ARGS.add_argument("--out", default=os.path.join(ROOT, "tmp", "failure-list", "chart-blocker-chains.json"), help="JSON file to write")
OPTIONS = ARGS.parse_args()
PKG = os.path.abspath(OPTIONS.pkg)
RUN = os.path.join(HERE, "convert-one.cjs")
SRC = os.path.join(os.path.abspath(OPTIONS.files), "charts") + os.sep
WORK = os.path.join(ROOT, "tmp", "failure-list", ".work")
os.makedirs(WORK, exist_ok=True)
NS = {"c": "http://schemas.openxmlformats.org/drawingml/2006/chart", "a": "http://schemas.openxmlformats.org/drawingml/2006/main",
      "r": "http://schemas.openxmlformats.org/officeDocument/2006/relationships", "mc": "http://schemas.openxmlformats.org/markup-compatibility/2006",
      "c14": "http://schemas.microsoft.com/office/drawing/2007/8/2/chart", "c16": "http://schemas.microsoft.com/office/drawing/2014/chart"}
for k, v in NS.items(): ET.register_namespace(k, v)
C = "{%s}" % NS["c"]; A = "{%s}" % NS["a"]
def strip(root, pred):
    n = 0
    for parent in root.iter():
        for child in list(parent):
            if pred(parent, child): parent.remove(child); n += 1
    return n
FIXES = [
    ("chart/plot/axis formatting", "fill and line styling on the chart area, plot area, axes, gridlines, legend and title",
     lambda r: strip(r, lambda p, c: c.tag == C + "spPr" and p.tag not in (C + "ser", C + "dPt"))),
    ("formatted chart text", "text formatting (font size, colour, typeface) on title, axes and legend",
     lambda r: strip(r, lambda p, c: c.tag in (C + "txPr", A + "defRPr", A + "rPr", A + "endParaRPr"))),
    ("data-label option showLegendKey", "the data-label block Office writes with every label switched off",
     lambda r: strip(r, lambda p, c: c.tag == C + "dLbls" and c.find(C + "showLegendKey") is not None)),
    ("firstSliceAng", "pie start angle (firstSliceAng=0)", lambda r: strip(r, lambda p, c: c.tag == C + "firstSliceAng")),
    ("scatterStyle lineMarker", "scatter style lineMarker", lambda r: [e.set("val", "marker") for e in r.iter(C + "scatterStyle")] and 1),
    ("barChart overlap", "bar overlap -27 and gap width 219 (Office's clustered default)", lambda r: [e.set("val", "0") for e in r.iter(C + "overlap")] and 1),
    ("chart series formatting a:ln", "series line formatting (width, colour, round caps; white pie borders)",
     lambda r: strip(r, lambda p, c: c.tag == A + "ln" and p.tag == C + "spPr")),
    ("chart series formatting a:effectLst", "empty effect list on a series", lambda r: strip(r, lambda p, c: c.tag == A + "effectLst")),
]
def run(data, name):
    name = os.path.join(WORK, name)
    open(name, "wb").write(data)
    out = subprocess.run(["node", RUN, PKG, name], capture_output=True, text=True).stdout.strip().splitlines()[-1]
    r = json.loads(out)["convert"]
    if r.get("ok"): return None
    m = re.search(r'unsupported:[a-z_]+: ([^"]*)', r.get("message", ""))
    return m.group(1) if m else r.get("message", "")[:100]
def rewrite(data, part, fn):
    zin = zipfile.ZipFile(io.BytesIO(data)); buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zout:
        for item in zin.infolist():
            b = zin.read(item.filename)
            if item.filename == part:
                root = ET.fromstring(b); fn(root); b = ET.tostring(root, xml_declaration=True, encoding="UTF-8")
            zout.writestr(item, b)
    return buf.getvalue()
summary = {}
for fmt, part in [("pptx", "ppt/charts/chart1.xml"), ("docx", "word/charts/chart1.xml"), ("xlsx", "xl/charts/chart1.xml")]:
    for kind in ["col", "bar", "col-stacked", "col-percent", "line", "line-markers", "pie", "doughnut", "area", "area-stacked", "scatter"]:
        data = open(f"{SRC}chart-{fmt}-office-{kind}.{fmt}", "rb").read()
        chain, err, step = [], run(data, f"{fmt}-{kind}-0.{fmt}"), 0
        while err:
            fix = next((f for f in FIXES if f[0] in err), None)
            if not fix: chain.append(f"STOP: {err}"); break
            chain.append(fix[1]); step += 1
            data = rewrite(data, part, fix[2]); err = run(data, f"{fmt}-{kind}-{step}.{fmt}")
        else:
            chain.append("then converts")
        summary[f"{fmt}-{kind}"] = chain
        print(f"{fmt:<4} {kind:<13} " + " | ".join(chain))
json.dump(summary, open(OPTIONS.out, "w"), indent=1)
shutil.rmtree(WORK)
