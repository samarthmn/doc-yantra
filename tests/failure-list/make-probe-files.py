#!/usr/bin/env python3
"""Make the squad-made probe files for the Office failure list (DK-26).

Every file is written from scratch by this script: hand-written OOXML and
pictures drawn with Pillow. Nothing is copied from any other file. Each file
tests one feature, so a refusal points at that feature.

Usage (from the doc-yantra root):
  python3 tests/failure-list/make-probe-files.py [<output-folder>]
The output folder defaults to tmp/failure-list/made (gitignored).
Writes <output-folder>/<area>/<id>.<ext>, the raw pictures in
<output-folder>/images/pictures/ and <output-folder>/manifest.json, whose
"path" values are relative to the output folder.
Output is deterministic: the same script gives the same bytes (with the same
Pillow and zlib); tests/failure-list/run-failure-list.mjs --check verifies the
SHA-256 of every file against the manifest and of the committed probe set in
tests/fixtures/office-probes/ against both.
"""

import hashlib
import io
import json
import os
import struct
import sys
import zipfile
import zlib

from PIL import Image, ImageDraw

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "tmp", "failure-list", "made")
FIXED_DT = (2026, 12, 12, 0, 0, 0)
ORIGIN = "squad-made by tests/failure-list/make-probe-files.py"
LICENCE = "AGPL-3.0-or-later"

A = "http://schemas.openxmlformats.org/drawingml/2006/main"
R = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
P = "http://schemas.openxmlformats.org/presentationml/2006/main"
C = "http://schemas.openxmlformats.org/drawingml/2006/chart"
W = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
WP = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
PIC = "http://schemas.openxmlformats.org/drawingml/2006/picture"
DGM = "http://schemas.openxmlformats.org/drawingml/2006/diagram"
DSP = "http://schemas.microsoft.com/office/drawing/2008/diagram"
XDR = "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"
S = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
MC = "http://schemas.openxmlformats.org/markup-compatibility/2006"
PKG_REL = "http://schemas.openxmlformats.org/package/2006/relationships"
CT_NS = "http://schemas.openxmlformats.org/package/2006/content-types"

RT = {
    "doc": R + "/officeDocument",
    "core": "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties",
    "app": R + "/extended-properties",
    "slide": R + "/slide",
    "layout": R + "/slideLayout",
    "master": R + "/slideMaster",
    "theme": R + "/theme",
    "image": R + "/image",
    "chart": R + "/chart",
    "package": R + "/package",
    "dgmData": R + "/diagramData",
    "dgmLayout": R + "/diagramLayout",
    "dgmStyle": R + "/diagramQuickStyle",
    "dgmColors": R + "/diagramColors",
    "dgmDrawing": "http://schemas.microsoft.com/office/2007/relationships/diagramDrawing",
    "styles": R + "/styles",
    "settings": R + "/settings",
    "sheet": R + "/worksheet",
    "drawing": R + "/drawing",
    "sst": R + "/sharedStrings",
}

CTYPE = {
    "pres": "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
    "slide": "application/vnd.openxmlformats-officedocument.presentationml.slide+xml",
    "layout": "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    "master": "application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml",
    "theme": "application/vnd.openxmlformats-officedocument.theme+xml",
    "chart": "application/vnd.openxmlformats-officedocument.drawingml.chart+xml",
    "dgmData": "application/vnd.openxmlformats-officedocument.drawingml.diagramData+xml",
    "dgmLayout": "application/vnd.openxmlformats-officedocument.drawingml.diagramLayout+xml",
    "dgmStyle": "application/vnd.openxmlformats-officedocument.drawingml.diagramStyle+xml",
    "dgmColors": "application/vnd.openxmlformats-officedocument.drawingml.diagramColors+xml",
    "dgmDrawing": "application/vnd.ms-office.drawingml.diagramDrawing+xml",
    "docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
    "wstyles": "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml",
    "settings": "application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml",
    "workbook": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
    "sheet": "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml",
    "sstyles": "application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml",
    "sst": "application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml",
    "xdrawing": "application/vnd.openxmlformats-officedocument.drawing+xml",
    "core": "application/vnd.openxmlformats-package.core-properties+xml",
    "app": "application/vnd.openxmlformats-officedocument.extended-properties+xml",
}

IMAGE_CT = {"png": "image/png", "jpeg": "image/jpeg", "gif": "image/gif", "tiff": "image/tiff"}

MANIFEST = []


# ---------------------------------------------------------------- packaging

def xml_head(body):
    return '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' + body


def rels_xml(rels):
    items = "".join(
        f'<Relationship Id="{rid}" Type="{RT[kind]}" Target="{target}"/>' for rid, kind, target in rels
    )
    return xml_head(f'<Relationships xmlns="{PKG_REL}">{items}</Relationships>')


def content_types(overrides, defaults=()):
    base = [("rels", "application/vnd.openxmlformats-package.relationships+xml"), ("xml", "application/xml")]
    base += list(defaults)
    seen = set()
    d = ""
    for ext, ct in base:
        if ext in seen:
            continue
        seen.add(ext)
        d += f'<Default Extension="{ext}" ContentType="{ct}"/>'
    o = "".join(f'<Override PartName="{name}" ContentType="{CTYPE[kind]}"/>' for name, kind in overrides)
    return xml_head(f'<Types xmlns="{CT_NS}">{d}{o}</Types>')


def zip_bytes(parts):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in parts:
            if isinstance(data, str):
                data = data.encode("utf-8")
            info = zipfile.ZipInfo(name, FIXED_DT)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            z.writestr(info, data)
    return buf.getvalue()


def core_xml(title):
    return xml_head(
        '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" '
        'xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" '
        'xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">'
        f"<dc:title>{title}</dc:title><dc:creator>Sprint Squad</dc:creator>"
        '<dcterms:created xsi:type="dcterms:W3CDTF">2026-12-12T00:00:00Z</dcterms:created>'
        '<dcterms:modified xsi:type="dcterms:W3CDTF">2026-12-12T00:00:00Z</dcterms:modified>'
        "</cp:coreProperties>"
    )


def app_xml():
    return xml_head(
        '<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">'
        "<Application>DocKosha Sprint 2 probe generator</Application></Properties>"
    )


def save(area, pid, ext, data, probes, expect=None, extra=None):
    folder = os.path.join(OUT, area)
    os.makedirs(folder, exist_ok=True)
    path = os.path.join(folder, f"{pid}.{ext}")
    with open(path, "wb") as fh:
        fh.write(data)
    entry = {
        "id": pid,
        "area": area,
        "format": ext,
        "path": f"{area}/{pid}.{ext}",
        "probes": probes,
        "sha256": hashlib.sha256(data).hexdigest(),
        "origin": ORIGIN,
        "licence": LICENCE,
    }
    if expect:
        entry["expected_from_code"] = expect
    if extra:
        entry.update(extra)
    MANIFEST.append(entry)


# ---------------------------------------------------------------- theme

THEME = xml_head(f"""<a:theme xmlns:a="{A}" name="Office Theme"><a:themeElements>
<a:clrScheme name="Office"><a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1>
<a:dk2><a:srgbClr val="44546A"/></a:dk2><a:lt2><a:srgbClr val="E7E6E6"/></a:lt2><a:accent1><a:srgbClr val="4472C4"/></a:accent1>
<a:accent2><a:srgbClr val="ED7D31"/></a:accent2><a:accent3><a:srgbClr val="A5A5A5"/></a:accent3><a:accent4><a:srgbClr val="FFC000"/></a:accent4>
<a:accent5><a:srgbClr val="5B9BD5"/></a:accent5><a:accent6><a:srgbClr val="70AD47"/></a:accent6><a:hlink><a:srgbClr val="0563C1"/></a:hlink>
<a:folHlink><a:srgbClr val="954F72"/></a:folHlink></a:clrScheme>
<a:fontScheme name="Office"><a:majorFont><a:latin typeface="Calibri Light"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>
<a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont></a:fontScheme>
<a:fmtScheme name="Office"><a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill>
<a:gradFill rotWithShape="1"><a:gsLst><a:gs pos="0"><a:schemeClr val="phClr"><a:lumMod val="110000"/><a:satMod val="105000"/><a:tint val="67000"/></a:schemeClr></a:gs>
<a:gs pos="100000"><a:schemeClr val="phClr"><a:lumMod val="105000"/><a:satMod val="109000"/><a:tint val="81000"/></a:schemeClr></a:gs></a:gsLst><a:lin ang="5400000" scaled="0"/></a:gradFill>
<a:gradFill rotWithShape="1"><a:gsLst><a:gs pos="0"><a:schemeClr val="phClr"><a:satMod val="103000"/><a:lumMod val="102000"/><a:tint val="94000"/></a:schemeClr></a:gs>
<a:gs pos="100000"><a:schemeClr val="phClr"><a:lumMod val="99000"/><a:satMod val="120000"/><a:shade val="78000"/></a:schemeClr></a:gs></a:gsLst><a:lin ang="5400000" scaled="0"/></a:gradFill></a:fillStyleLst>
<a:lnStyleLst><a:ln w="6350" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln>
<a:ln w="12700" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln>
<a:ln w="19050" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln></a:lnStyleLst>
<a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle>
<a:effectStyle><a:effectLst><a:outerShdw blurRad="57150" dist="19050" dir="5400000" algn="ctr" rotWithShape="0"><a:srgbClr val="000000"><a:alpha val="63000"/></a:srgbClr></a:outerShdw></a:effectLst></a:effectStyle></a:effectStyleLst>
<a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"><a:tint val="95000"/><a:satMod val="170000"/></a:schemeClr></a:solidFill>
<a:gradFill rotWithShape="1"><a:gsLst><a:gs pos="0"><a:schemeClr val="phClr"><a:tint val="93000"/><a:satMod val="150000"/><a:shade val="98000"/><a:lumMod val="102000"/></a:schemeClr></a:gs>
<a:gs pos="100000"><a:schemeClr val="phClr"><a:shade val="63000"/><a:satMod val="120000"/></a:schemeClr></a:gs></a:gsLst><a:lin ang="5400000" scaled="0"/></a:gradFill></a:bgFillStyleLst></a:fmtScheme>
</a:themeElements></a:theme>""")


# ---------------------------------------------------------------- pictures

def scene(mode="RGB", size=(240, 160)):
    img = Image.new("RGB", size, (255, 255, 255))
    d = ImageDraw.Draw(img)
    d.rectangle([10, 10, 110, 80], fill=(68, 114, 196))
    d.ellipse([120, 20, 230, 130], fill=(237, 125, 49))
    d.polygon([(20, 150), (100, 95), (110, 150)], fill=(112, 173, 71))
    d.line([(0, 0), (239, 159)], fill=(0, 0, 0), width=3)
    return img.convert(mode) if mode != "RGB" else img


def gif_frames(kind):
    """The frames of a GIF kind as palette images (index 0 is the transparent one's clear colour)."""
    if kind == "gif":
        return [scene().convert("P", palette=Image.ADAPTIVE, colors=16)]
    if kind == "gif-transparent":
        img = Image.new("P", (240, 160), 0)
        img.putpalette([255, 255, 255, 68, 114, 196, 237, 125, 49] + [0, 0, 0] * 253)
        d = ImageDraw.Draw(img)
        d.rectangle([10, 10, 110, 80], fill=1)
        d.ellipse([120, 20, 230, 130], fill=2)
        return [img]
    if kind == "gif-animated":
        frames = []
        for colour in [(200, 30, 30), (30, 160, 60), (30, 60, 200)]:
            f = Image.new("RGB", (240, 160), (255, 255, 255))
            ImageDraw.Draw(f).rectangle([20, 20, 220, 140], fill=colour)
            frames.append(f.convert("P", palette=Image.ADAPTIVE, colors=8))
        return frames
    raise ValueError(kind)


def picture_bytes(kind):
    """Returns (bytes, extension used in the package, content-type key)."""
    buf = io.BytesIO()
    if kind == "png":
        scene().save(buf, "PNG")
        return buf.getvalue(), "png", "png"
    if kind == "jpeg":
        scene().save(buf, "JPEG", quality=90)
        return buf.getvalue(), "jpeg", "jpeg"
    if kind == "gif":
        gif_frames(kind)[0].save(buf, "GIF")
        return buf.getvalue(), "gif", "gif"
    if kind == "gif-transparent":
        gif_frames(kind)[0].save(buf, "GIF", transparency=0)
        return buf.getvalue(), "gif", "gif"
    if kind == "gif-animated":
        frames = gif_frames(kind)
        frames[0].save(buf, "GIF", save_all=True, append_images=frames[1:], duration=500, loop=0)
        return buf.getvalue(), "gif", "gif"
    tiff = {
        "tif-none": ("RGB", None),
        "tif-lzw": ("RGB", "tiff_lzw"),
        "tif-deflate": ("RGB", "tiff_adobe_deflate"),
        "tif-packbits": ("RGB", "packbits"),
        "tif-jpeg": ("RGB", "jpeg"),
        "tif-g4": ("1", "group4"),
        "tif-gray": ("L", "tiff_lzw"),
        "tif-gray16": ("I;16", None),
        "tif-palette": ("P", "tiff_lzw"),
        "tif-cmyk": ("CMYK", "tiff_lzw"),
        "tif-rgba": ("RGBA", "tiff_lzw"),
    }
    if kind in tiff:
        mode, compression = tiff[kind]
        if mode == "P":
            img = scene().convert("P", palette=Image.ADAPTIVE, colors=16)
        elif mode == "I;16":
            img = scene().convert("L").convert("I").point(lambda v: v * 256).convert("I;16")
        elif mode == "RGBA":
            img = scene().convert("RGBA")
            img.putalpha(Image.new("L", img.size, 200))
        else:
            img = scene().convert(mode)
        kwargs = {"compression": compression} if compression else {}
        img.save(buf, "TIFF", **kwargs)
        return buf.getvalue(), "tiff", "tiff"
    if kind == "tif-multipage":
        pages = [scene(), Image.new("RGB", (240, 160), (200, 30, 30))]
        pages[0].save(buf, "TIFF", save_all=True, append_images=pages[1:], compression="tiff_lzw")
        return buf.getvalue(), "tiff", "tiff"
    if kind == "tif-as-png":
        scene().save(buf, "TIFF", compression="tiff_lzw")
        return buf.getvalue(), "png", "png"
    raise ValueError(kind)


# ---------------------------------------------------------------- decode pictures (DK-22)
#
# tests/image-core/decode_test.rs decodes these: every TIFF kind the spec lists, drawn
# small (64 x 40) and stored in three strips with a short last one, the PNG pictures they
# must decode to, and the kinds and broken files that must be refused. They are raw
# pictures, not failure-list files, so they stay out of manifest.json; pictures.json
# lists them, and the copies in tests/fixtures/office-probes/images/pictures/ have
# entries in that folder's manifest.

def decode_scene():
    img = Image.new("RGB", (64, 40), (255, 255, 255))
    d = ImageDraw.Draw(img)
    d.rectangle([3, 3, 28, 20], fill=(68, 114, 196))
    d.ellipse([32, 5, 60, 33], fill=(237, 125, 49))
    d.polygon([(5, 37), (25, 24), (28, 37)], fill=(112, 173, 71))
    d.line([(0, 0), (63, 39)], fill=(0, 0, 0), width=1)
    return img


def decode_alpha():
    """Four levels of alpha: a part-clear background, a clear strip, opaque and part-clear shapes."""
    a = Image.new("L", (64, 40), 96)
    d = ImageDraw.Draw(a)
    d.rectangle([40, 35, 62, 38], fill=0)
    d.rectangle([3, 3, 28, 20], fill=255)
    d.ellipse([32, 5, 60, 33], fill=160)
    d.polygon([(5, 37), (25, 24), (28, 37)], fill=64)
    return a


def decode_colour(name):
    img = decode_scene()
    if name == "bilevel":
        return img.convert("1")
    if name == "gray":
        return img.convert("L")
    if name == "gray16":
        # The top byte of each 16-bit sample is the 8-bit grey, so it decodes to ref-gray.png.
        return img.convert("L").convert("I").point(lambda v: v * 257).convert("I;16")
    if name == "palette":
        return img.convert("P", palette=Image.ADAPTIVE, colors=16)
    if name == "rgb":
        return img
    if name in ("rgba", "gray-alpha"):
        img = img.convert("RGBA" if name == "rgba" else "LA")
        img.putalpha(decode_alpha())
        return img
    if name == "cmyk":
        # Black ink as well as cyan, magenta and yellow, so all four inks reach the formula.
        raw, out = img.tobytes(), bytearray()
        for i in range(0, len(raw), 3):
            rgb = raw[i:i + 3]
            k = 255 - max(rgb)
            out += bytes([0, 0, 0, 255] if k == 255 else [round((255 - v - k) * 255 / (255 - k)) for v in rgb] + [k])
        return Image.frombytes("CMYK", img.size, bytes(out))
    if name == "ycbcr":
        return img.convert("YCbCr")
    raise ValueError(name)


def pillow_tiff(img, compression=None, tags=None, **options):
    buf = io.BytesIO()
    if compression:
        options["compression"] = compression
    # RowsPerStrip 16: three strips, the last one short.
    img.save(buf, "TIFF", tiffinfo={278: 16, **(tags or {})}, **options)
    return buf.getvalue()


TIFF_TYPES = {1: "B", 2: "B", 3: "H", 4: "I", 7: "B"}


def tiff_file(entries, chunks):
    """A little-endian one-page TIFF written by hand: header, directory, tag values, then the
    strips or tiles. `entries` lists (tag, type, values); the values "OFFSETS" and "COUNTS"
    stand for where the chunks start and how long they are."""
    entries = sorted(entries)
    values_at = 8 + 2 + 12 * len(entries) + 4
    sizes = [(len(chunks) if isinstance(v, str) else len(v)) * struct.calcsize(TIFF_TYPES[t]) for _, t, v in entries]
    data_at = values_at + sum(size + size % 2 for size in sizes if size > 4)
    offsets, counts, data = [], [], bytearray()
    for chunk in chunks:
        offsets.append(data_at + len(data))
        counts.append(len(chunk))
        data += chunk + b"\0" * (len(chunk) % 2)
    ifd, blobs = bytearray(struct.pack("<H", len(entries))), bytearray()
    for tag, typ, values in entries:
        if isinstance(values, str):
            values = offsets if values == "OFFSETS" else counts
        raw = struct.pack("<" + TIFF_TYPES[typ] * len(values), *values)
        if len(raw) > 4:
            field = struct.pack("<I", values_at + len(blobs))
            blobs += raw + b"\0" * (len(raw) % 2)
        else:
            field = raw.ljust(4, b"\0")
        ifd += struct.pack("<HHI", tag, typ, len(values)) + field
    ifd += struct.pack("<I", 0)
    return b"II*\0" + struct.pack("<I", 8) + bytes(ifd) + bytes(blobs) + bytes(data)


def strips(rows, row_bytes, rows_per_strip=16):
    return [rows[i * row_bytes:(i + rows_per_strip) * row_bytes] for i in range(0, len(rows) // row_bytes, rows_per_strip)]


def decode_pictures():
    """Returns [(file name, bytes, what it probes)]."""
    out = []
    references = {
        "bilevel": "black and white", "gray": "8-bit grey", "palette": "16-colour palette", "rgb": "RGB",
        "rgba": "RGB with four levels of alpha", "gray-alpha": "grey with four levels of alpha",
        "cmyk": "the CMYK picture through the plain formula",
    }
    for name, text in references.items():
        img = decode_colour(name)
        if name == "cmyk":
            img = img.convert("RGB")
        buf = io.BytesIO()
        img.save(buf, "PNG")
        out.append((f"ref-{name}.png", buf.getvalue(), f"Reference for the decode pictures: {text}"))
    compressions = [("none", None, "no compression"), ("lzw", "tiff_lzw", "LZW"),
                    ("deflate", "tiff_adobe_deflate", "Deflate"), ("packbits", "packbits", "PackBits")]
    colours = {"bilevel": "black and white", "gray": "8-bit grey", "gray16": "16-bit grey", "palette": "palette colour",
               "rgb": "RGB", "rgba": "RGB with alpha", "cmyk": "CMYK"}
    for cname, compression, ctext in compressions:
        for colour, text in colours.items():
            out.append((f"tiff-{cname}-{colour}.tiff", pillow_tiff(decode_colour(colour), compression),
                        f"TIFF, {text}, {ctext}"))
    for colour, text in [("gray", "8-bit grey"), ("rgb", "RGB"), ("cmyk", "CMYK"), ("ycbcr", "YCbCr")]:
        out.append((f"tiff-jpeg-{colour}.tiff", pillow_tiff(decode_colour(colour), "jpeg", quality=90),
                    f"TIFF, {text}, JPEG"))
    out.append(("tiff-g4-bilevel.tiff", pillow_tiff(decode_colour("bilevel"), "group4"),
                "TIFF, black and white, CCITT Group 4 (black is zero)"))
    out.append(("tiff-g4-bilevel-white-is-zero.tiff", pillow_tiff(decode_colour("bilevel"), "group4", {262: 0}),
                "TIFF, black and white, CCITT Group 4 (white is zero, as fax machines write it)"))
    out.append(("tiff-lzw-rgb-predictor.tiff", pillow_tiff(decode_colour("rgb"), "tiff_lzw", {317: 2}),
                "TIFF, RGB, LZW with the horizontal predictor"))
    out.append(("tiff-lzw-gray-alpha.tiff", pillow_tiff(decode_colour("gray-alpha"), "tiff_lzw"),
                "TIFF, 8-bit grey with alpha, LZW"))

    palette = decode_colour("palette")
    colours16 = (palette.getpalette() + [0] * 48)[:48]
    colour_map = [v * 257 for v in colours16[0::3] + colours16[1::3] + colours16[2::3]]
    indices = palette.tobytes()
    packed = bytes((indices[i] << 4) | indices[i + 1] for i in range(0, len(indices), 2))
    out.append(("tiff-none-palette4.tiff", tiff_file([
        (256, 3, [64]), (257, 3, [40]), (258, 3, [4]), (259, 3, [1]), (262, 3, [3]), (273, 4, "OFFSETS"),
        (277, 3, [1]), (278, 3, [16]), (279, 4, "COUNTS"), (284, 3, [1]), (320, 3, colour_map),
    ], strips(packed, 32)), "TIFF, 4-bit palette colour, no compression (written by hand)"))

    rgba = decode_colour("rgba").tobytes()
    premultiplied = bytearray()
    for i in range(0, len(rgba), 4):
        a = rgba[i + 3]
        premultiplied += bytes([round(v * a / 255) for v in rgba[i:i + 3]] + [a])
    out.append(("tiff-deflate-rgba-premultiplied.tiff", tiff_file([
        (256, 3, [64]), (257, 3, [40]), (258, 3, [8, 8, 8, 8]), (259, 3, [8]), (262, 3, [2]), (273, 4, "OFFSETS"),
        (277, 3, [4]), (278, 3, [16]), (279, 4, "COUNTS"), (284, 3, [1]), (338, 3, [1]),
    ], [zlib.compress(s, 9) for s in strips(bytes(premultiplied), 256)]),
        "TIFF, RGB with premultiplied (associated) alpha, Deflate (written by hand)"))

    buf = io.BytesIO()
    decode_scene().save(buf, "JPEG", quality=90, subsampling=2)
    jfif = buf.getvalue()
    ycbcr = [(256, 3, [64]), (257, 3, [40]), (258, 3, [8, 8, 8]), (262, 3, [6]), (273, 4, "OFFSETS"),
             (277, 3, [3]), (278, 3, [40]), (279, 4, "COUNTS"), (284, 3, [1]), (530, 3, [2, 2])]
    out.append(("tiff-jpeg-ycbcr-subsampled.tiff", tiff_file(ycbcr + [(259, 3, [7])], [jfif]),
                "TIFF, YCbCr with 2 x 2 chroma subsampling, JPEG, as scanners write it (written by hand)"))

    # Pictures that must be refused.
    gray = decode_colour("gray")
    out.append(("tiff-tiled.tiff", tiff_file([
        (256, 3, [64]), (257, 3, [40]), (258, 3, [8]), (259, 3, [1]), (262, 3, [1]), (277, 3, [1]),
        (284, 3, [1]), (322, 3, [16]), (323, 3, [16]), (324, 4, "OFFSETS"), (325, 4, "COUNTS"),
    ], [gray.crop((x, y, x + 16, y + 16)).tobytes() for y in range(0, 48, 16) for x in range(0, 64, 16)]),
        "Refused: tiled TIFF, 16 x 16 tiles (written by hand)"))
    out.append(("tiff-float.tiff", pillow_tiff(gray.convert("F")), "Refused: TIFF with 32-bit floating-point samples"))
    out.append(("tiff-group3.tiff", pillow_tiff(decode_colour("bilevel"), "group3"), "Refused: TIFF, CCITT Group 3 fax"))
    out.append(("tiff-bigtiff.tiff", pillow_tiff(gray, big_tiff=True), "Refused: BigTIFF"))
    out.append(("tiff-old-jpeg.tiff", tiff_file(ycbcr + [(259, 3, [6]), (512, 3, [1]), (513, 4, "OFFSETS"),
                                                         (514, 4, "COUNTS")], [jfif]),
                "Refused: TIFF, old-style JPEG (compression 6) (written by hand)"))
    out.append(("tiff-over-limit.tiff", tiff_file([
        (256, 3, [10000]), (257, 3, [5001]), (258, 3, [8]), (259, 3, [1]), (262, 3, [1]), (273, 4, "OFFSETS"),
        (277, 3, [1]), (278, 3, [5001]), (279, 4, [10000 * 5001]), (284, 3, [1]),
    ], [bytes(64)]), "Refused: TIFF header claiming 10,000 x 5,001 pixels, with 64 bytes of pixels (written by hand)"))
    out.append(("tiff-truncated.tiff", pillow_tiff(decode_colour("rgb"))[:-1000],
                "Refused: TIFF whose strips are cut short"))
    buf = io.BytesIO()
    Image.new("P", (1, 1), 0).save(buf, "GIF")
    tiny = bytearray(buf.getvalue())
    tiny[6:10] = struct.pack("<HH", 10000, 5001)
    out.append(("gif-over-limit.gif", bytes(tiny),
                "Refused: GIF whose screen claims 10,000 x 5,001 pixels, with a 1 x 1 frame (edited by hand)"))
    whole = picture_bytes("gif")[0]
    out.append(("gif-truncated.gif", whole[:len(whole) // 2], "Refused: GIF cut off half-way through its picture"))

    for kind, text in [("gif", "the static GIF"), ("gif-transparent", "the transparent GIF"),
                       ("gif-animated", "the animated GIF's first frame")]:
        buf = io.BytesIO()
        if kind == "gif-transparent":
            gif_frames(kind)[0].save(buf, "PNG", transparency=0)
        else:
            gif_frames(kind)[0].save(buf, "PNG")
        out.append((f"ref-{kind}.png", buf.getvalue(), f"Reference: {text}"))
    return out


# ---------------------------------------------------------------- PPTX

MASTER = xml_head(f"""<p:sldMaster xmlns:a="{A}" xmlns:r="{R}" xmlns:p="{P}"><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill><a:effectLst/></p:bgPr></p:bg>
<p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
<p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
<p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>
<p:txStyles><p:titleStyle><a:lvl1pPr algn="l"><a:defRPr sz="4400" kern="1200"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill><a:latin typeface="+mj-lt"/></a:defRPr></a:lvl1pPr></p:titleStyle>
<p:bodyStyle><a:lvl1pPr marL="0" indent="0" algn="l"><a:buNone/><a:defRPr sz="2800" kern="1200"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill><a:latin typeface="+mn-lt"/></a:defRPr></a:lvl1pPr></p:bodyStyle>
<p:otherStyle><a:lvl1pPr marL="0" algn="l"><a:defRPr sz="1800" kern="1200"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill><a:latin typeface="+mn-lt"/></a:defRPr></a:lvl1pPr></p:otherStyle></p:txStyles></p:sldMaster>""")

LAYOUT = xml_head(f"""<p:sldLayout xmlns:a="{A}" xmlns:r="{R}" xmlns:p="{P}" type="blank" preserve="1"><p:cSld name="Blank"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>""")


TITLE_BOX = (
    '<p:sp><p:nvSpPr><p:cNvPr id="20" name="TextBox 19"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="76200"/>'
    '<a:ext cx="11277600" cy="533400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="square" rtlCol="0"/>'
    '<a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="2000"/><a:t>Sprint 2 probe slide</a:t></a:r></a:p></p:txBody></p:sp>'
)


def pptx(shapes, slide_rels=(), extra_parts=(), extra_overrides=(), defaults=(), bg="", title=True):
    """A one-slide 16:9 deck with a master, a blank layout, the Office theme and a one-line title."""
    if title:
        shapes = TITLE_BOX + shapes
    slide = xml_head(
        f'<p:sld xmlns:a="{A}" xmlns:r="{R}" xmlns:p="{P}"><p:cSld>{bg}<p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/>'
        f"<p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld>"
        "<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
    )
    pres = xml_head(
        f'<p:presentation xmlns:a="{A}" xmlns:r="{R}" xmlns:p="{P}"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>'
        '<p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>'
    )
    overrides = [
        ("/ppt/presentation.xml", "pres"),
        ("/ppt/slideMasters/slideMaster1.xml", "master"),
        ("/ppt/slideLayouts/slideLayout1.xml", "layout"),
        ("/ppt/slides/slide1.xml", "slide"),
        ("/ppt/theme/theme1.xml", "theme"),
        ("/docProps/core.xml", "core"),
        ("/docProps/app.xml", "app"),
    ] + list(extra_overrides)
    parts = [
        ("[Content_Types].xml", content_types(overrides, defaults)),
        ("_rels/.rels", rels_xml([("rId1", "doc", "ppt/presentation.xml"), ("rId2", "core", "docProps/core.xml"), ("rId3", "app", "docProps/app.xml")])),
        ("docProps/core.xml", core_xml("Sprint 2 probe")),
        ("docProps/app.xml", app_xml()),
        ("ppt/presentation.xml", pres),
        ("ppt/_rels/presentation.xml.rels", rels_xml([("rId1", "master", "slideMasters/slideMaster1.xml"), ("rId2", "slide", "slides/slide1.xml"), ("rId3", "theme", "theme/theme1.xml")])),
        ("ppt/slideMasters/slideMaster1.xml", MASTER),
        ("ppt/slideMasters/_rels/slideMaster1.xml.rels", rels_xml([("rId1", "layout", "../slideLayouts/slideLayout1.xml"), ("rId2", "theme", "../theme/theme1.xml")])),
        ("ppt/slideLayouts/slideLayout1.xml", LAYOUT),
        ("ppt/slideLayouts/_rels/slideLayout1.xml.rels", rels_xml([("rId1", "master", "../slideMasters/slideMaster1.xml")])),
        ("ppt/theme/theme1.xml", THEME),
        ("ppt/slides/slide1.xml", slide),
        ("ppt/slides/_rels/slide1.xml.rels", rels_xml([("rId1", "layout", "../slideLayouts/slideLayout1.xml")] + list(slide_rels))),
    ] + list(extra_parts)
    return zip_bytes(parts)


def label_run(text, colour="FFFFFF", size=1800):
    return (
        f'<a:p><a:pPr algn="ctr"/><a:r><a:rPr lang="en-US" sz="{size}"><a:solidFill><a:srgbClr val="{colour}"/></a:solidFill>'
        f'</a:rPr><a:t>{text}</a:t></a:r></a:p>'
    )


def sp(preset, label="", spid=2, x=2286000, y=1143000, cx=3657600, cy=2286000, sppr_extra="",
       fill='<a:solidFill><a:srgbClr val="4472C4"/></a:solidFill>',
       line='<a:ln w="12700"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill></a:ln>',
       style="", xfrm_attrs="", geom=None, nv_extra="", body_pr='<a:bodyPr rtlCol="0" anchor="ctr"/>'):
    geometry = geom if geom is not None else f'<a:prstGeom prst="{preset}"><a:avLst/></a:prstGeom>'
    text = f'<p:txBody>{body_pr}<a:lstStyle/>{label_run(label)}</p:txBody>' if label else ""
    return (
        f'<p:sp><p:nvSpPr><p:cNvPr id="{spid}" name="Shape {spid}">{nv_extra}</p:cNvPr><p:cNvSpPr/><p:nvPr/></p:nvSpPr>'
        f'<p:spPr><a:xfrm{xfrm_attrs}><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm>{geometry}{fill}{line}{sppr_extra}</p:spPr>'
        f"{style}{text}</p:sp>"
    )


def cxn(preset, spid=2, x=2286000, y=1143000, cx=3657600, cy=2286000, line_extra=""):
    return (
        f'<p:cxnSp><p:nvCxnSpPr><p:cNvPr id="{spid}" name="Connector {spid}"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr>'
        f'<p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="{preset}"><a:avLst/></a:prstGeom>'
        f'<a:ln w="28575"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill>{line_extra}</a:ln></p:spPr></p:cxnSp>'
    )


def pic(rid, spid=3, x=1524000, y=1143000, cx=4572000, cy=3048000, geom="rect"):
    return (
        f'<p:pic><p:nvPicPr><p:cNvPr id="{spid}" name="Picture {spid}"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr>'
        f'<p:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>'
        f'<p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="{geom}"><a:avLst/></a:prstGeom></p:spPr></p:pic>'
    )


# All 187 DrawingML preset shapes (ECMA-376 ST_ShapeType), grouped the way PowerPoint's Insert Shape menu groups them.
PRESETS = {
    "lines and connectors": ["line", "lineInv", "straightConnector1", "bentConnector2", "bentConnector3", "bentConnector4",
                             "bentConnector5", "curvedConnector2", "curvedConnector3", "curvedConnector4", "curvedConnector5"],
    "rectangles": ["rect", "roundRect", "round1Rect", "round2SameRect", "round2DiagRect", "snipRoundRect", "snip1Rect",
                   "snip2SameRect", "snip2DiagRect"],
    "basic shapes": ["ellipse", "triangle", "rtTriangle", "parallelogram", "trapezoid", "nonIsoscelesTrapezoid", "diamond",
                     "pentagon", "hexagon", "heptagon", "octagon", "decagon", "dodecagon", "pie", "chord", "teardrop",
                     "frame", "halfFrame", "corner", "diagStripe", "plus", "plaque", "can", "cube", "bevel", "donut",
                     "noSmoking", "blockArc", "foldedCorner", "smileyFace", "heart", "lightningBolt", "sun", "moon",
                     "cloud", "arc", "bracketPair", "bracePair", "leftBracket", "rightBracket", "leftBrace", "rightBrace",
                     "pieWedge", "funnel", "gear6", "gear9", "cornerTabs", "squareTabs", "plaqueTabs", "chartX",
                     "chartStar", "chartPlus"],
    "block arrows": ["rightArrow", "leftArrow", "upArrow", "downArrow", "leftRightArrow", "upDownArrow", "quadArrow",
                     "leftRightUpArrow", "bentArrow", "uturnArrow", "leftUpArrow", "bentUpArrow", "curvedRightArrow",
                     "curvedLeftArrow", "curvedUpArrow", "curvedDownArrow", "stripedRightArrow", "notchedRightArrow",
                     "homePlate", "chevron", "rightArrowCallout", "downArrowCallout", "leftArrowCallout", "upArrowCallout",
                     "leftRightArrowCallout", "upDownArrowCallout", "quadArrowCallout", "circularArrow",
                     "leftCircularArrow", "leftRightCircularArrow", "swooshArrow"],
    "equation shapes": ["mathPlus", "mathMinus", "mathMultiply", "mathDivide", "mathEqual", "mathNotEqual"],
    "flowchart": ["flowChartProcess", "flowChartAlternateProcess", "flowChartDecision", "flowChartInputOutput",
                  "flowChartPredefinedProcess", "flowChartInternalStorage", "flowChartDocument", "flowChartMultidocument",
                  "flowChartTerminator", "flowChartPreparation", "flowChartManualInput", "flowChartManualOperation",
                  "flowChartConnector", "flowChartOffpageConnector", "flowChartPunchedCard", "flowChartPunchedTape",
                  "flowChartSummingJunction", "flowChartOr", "flowChartCollate", "flowChartSort", "flowChartExtract",
                  "flowChartMerge", "flowChartOnlineStorage", "flowChartDelay", "flowChartMagneticTape",
                  "flowChartMagneticDisk", "flowChartMagneticDrum", "flowChartDisplay", "flowChartOfflineStorage"],
    "stars and banners": ["irregularSeal1", "irregularSeal2", "star4", "star5", "star6", "star7", "star8", "star10",
                          "star12", "star16", "star24", "star32", "ribbon2", "ribbon", "ellipseRibbon2", "ellipseRibbon",
                          "verticalScroll", "horizontalScroll", "wave", "doubleWave", "leftRightRibbon"],
    "callouts": ["wedgeRectCallout", "wedgeRoundRectCallout", "wedgeEllipseCallout", "cloudCallout", "borderCallout1",
                 "borderCallout2", "borderCallout3", "accentCallout1", "accentCallout2", "accentCallout3", "callout1",
                 "callout2", "callout3", "accentBorderCallout1", "accentBorderCallout2", "accentBorderCallout3"],
    "action buttons": ["actionButtonBackPrevious", "actionButtonForwardNext", "actionButtonBeginning", "actionButtonEnd",
                       "actionButtonHome", "actionButtonInformation", "actionButtonReturn", "actionButtonMovie",
                       "actionButtonDocument", "actionButtonSound", "actionButtonHelp", "actionButtonBlank"],
}
LINE_PRESETS = set(PRESETS["lines and connectors"])
CODE_SUPPORTED = {
    "rect", "roundRect", "ellipse", "triangle", "rtTriangle", "diamond", "parallelogram", "trapezoid", "pentagon",
    "hexagon", "octagon", "rightArrow", "leftArrow", "upArrow", "downArrow", "leftRightArrow", "chevron", "plus",
    "star4", "star5", "pie", "arc", "chord", "line", "straightConnector1", "bentConnector2", "bentConnector3",
    "bentConnector4", "bentConnector5",
}
LOOKALIKE = {"bentConnector2", "bentConnector4", "bentConnector5"}


def make_shapes():
    total = 0
    for group, names in PRESETS.items():
        for name in names:
            total += 1
            if name in LINE_PRESETS:
                data = pptx(cxn(name))
            else:
                data = pptx(sp(name, label=name[:12]))
            supported = name in CODE_SUPPORTED or "callout" in name.lower()
            note = "converts" if supported else "fails: shape_geometry"
            if "callout" in name.lower():
                note = "converts, but every callout is drawn as the same tailed box (geometry.rs:253)"
            if name in LOOKALIKE:
                note = "converts, but every bent connector is drawn as the same Z (geometry.rs:238)"
            save("shapes", f"shp-{name}", "pptx", data, f"PowerPoint preset shape '{name}' ({group}), plain solid fill and line", note,
                 {"group": group, "preset": name})
    assert total == 187, total

    style = (
        '<p:style><a:lnRef idx="2"><a:schemeClr val="accent1"><a:shade val="50000"/></a:schemeClr></a:lnRef>'
        '<a:fillRef idx="1"><a:schemeClr val="accent1"/></a:fillRef><a:effectRef idx="0"><a:schemeClr val="accent1"/></a:effectRef>'
        '<a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style>'
    )
    probes = [
        ("shp-style-inserted-rect", sp("rect", "Inserted", fill="", line="", style=style),
         "A rectangle as PowerPoint's Insert > Shape writes it: fill and line come from the theme via p:style"),
        ("shp-style-inserted-arrow", sp("rightArrow", "Inserted", fill="", line="", style=style),
         "A right arrow as Insert > Shape writes it (p:style theme refs)"),
        ("shp-style-explicit-plus-pstyle", sp("rect", "Styled", style=style),
         "Rectangle with explicit fill and line plus the p:style block PowerPoint keeps"),
        ("shp-effect-empty-effectlst", sp("rect", "Empty effects", sppr_extra="<a:effectLst/>"),
         "Rectangle with an empty a:effectLst (no visible effect)"),
        ("shp-effect-shadow", sp("rect", "Shadow", sppr_extra='<a:effectLst><a:outerShdw blurRad="50800" dist="38100" dir="2700000" algn="tl" rotWithShape="0"><a:prstClr val="black"><a:alpha val="40000"/></a:prstClr></a:outerShdw></a:effectLst>'),
         "Rectangle with an outer shadow"),
        ("shp-effect-glow", sp("ellipse", "Glow", sppr_extra='<a:effectLst><a:glow rad="139700"><a:srgbClr val="FFC000"><a:alpha val="40000"/></a:srgbClr></a:glow></a:effectLst>'),
         "Ellipse with a glow"),
        ("shp-effect-softedge", sp("rect", "Soft edge", sppr_extra='<a:effectLst><a:softEdge rad="63500"/></a:effectLst>'),
         "Rectangle with soft edges"),
        ("shp-effect-reflection", sp("rect", "Reflection", sppr_extra='<a:effectLst><a:reflection blurRad="6350" stA="50000" endA="300" endPos="55000" dir="5400000" sy="-100000" algn="bl" rotWithShape="0"/></a:effectLst>'),
         "Rectangle with a reflection"),
        ("shp-3d-bevel", sp("rect", "Bevel", sppr_extra='<a:scene3d><a:camera prst="orthographicFront"/><a:lightRig rig="threePt" dir="t"/></a:scene3d><a:sp3d><a:bevelT/></a:sp3d>'),
         "Rectangle with a 3D bevel"),
        ("shp-line-dash", sp("rect", "Dashed", line='<a:ln w="19050"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill><a:prstDash val="dash"/></a:ln>'),
         "Rectangle with a dashed outline"),
        ("shp-line-dash-solid", sp("rect", "Solid dash", line='<a:ln w="19050"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill><a:prstDash val="solid"/></a:ln>'),
         "Rectangle whose outline says prstDash=solid, as Office often writes"),
        ("shp-line-join-miter", sp("rect", "Miter", line='<a:ln w="19050"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill><a:miter lim="800000"/></a:ln>'),
         "Rectangle with an explicit miter line join, as Office often writes"),
        ("shp-line-join-round", sp("rect", "Round join", line='<a:ln w="19050"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill><a:round/></a:ln>'),
         "Rectangle with a round line join"),
        ("shp-line-cap-round", sp("rect", "Round cap", line='<a:ln w="19050" cap="rnd"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill></a:ln>'),
         "Rectangle with round line caps"),
        ("shp-line-compound", sp("rect", "Double", line='<a:ln w="38100" cmpd="dbl"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill></a:ln>'),
         "Rectangle with a double (compound) outline"),
        ("shp-arrowheads-line", cxn("straightConnector1", line_extra='<a:headEnd type="none"/><a:tailEnd type="triangle"/>'),
         "Straight connector with an arrowhead at its end"),
        ("shp-arrowheads-bent", cxn("bentConnector3", line_extra='<a:headEnd type="oval"/><a:tailEnd type="stealth"/>'),
         "Elbow connector with arrowheads at both ends"),
        ("shp-gradient-fill", sp("rect", "Gradient", fill='<a:gradFill><a:gsLst><a:gs pos="0"><a:srgbClr val="4472C4"/></a:gs><a:gs pos="100000"><a:srgbClr val="ED7D31"/></a:gs></a:gsLst><a:lin ang="0" scaled="0"/></a:gradFill>'),
         "Rectangle with a linear gradient fill"),
        ("shp-pattern-fill", sp("rect", "Pattern", fill='<a:pattFill prst="ltDnDiag"><a:fgClr><a:srgbClr val="4472C4"/></a:fgClr><a:bgClr><a:srgbClr val="FFFFFF"/></a:bgClr></a:pattFill>'),
         "Rectangle with a pattern fill"),
        ("shp-rotated-arrow", sp("rightArrow", "Rotated", xfrm_attrs=' rot="2700000"'), "Right arrow rotated 45 degrees"),
        ("shp-flipped-triangle", sp("rtTriangle", "Flipped", xfrm_attrs=' flipH="1"'), "Right triangle flipped horizontally"),
        ("shp-adjusted-roundrect", sp("roundRect", "Adjusted", geom='<a:prstGeom prst="roundRect"><a:avLst><a:gd name="adj" fmla="val 40000"/></a:avLst></a:prstGeom>'),
         "Rounded rectangle with a changed corner radius"),
        ("shp-custgeom-freeform", sp(None, "Freeform", geom='<a:custGeom><a:avLst/><a:gdLst/><a:ahLst/><a:cxnLst/><a:rect l="0" t="0" r="r" b="b"/><a:pathLst><a:path w="3657600" h="2286000"><a:moveTo><a:pt x="0" y="2286000"/></a:moveTo><a:lnTo><a:pt x="1828800" y="0"/></a:lnTo><a:cubicBezTo><a:pt x="2400000" y="600000"/><a:pt x="3000000" y="1200000"/><a:pt x="3657600" y="2286000"/></a:cubicBezTo><a:close/></a:path></a:pathLst></a:custGeom>'),
         "Freeform shape (custGeom) with straight and curved segments"),
        ("shp-custgeom-arcto", sp(None, "Arc path", geom='<a:custGeom><a:avLst/><a:gdLst/><a:ahLst/><a:cxnLst/><a:rect l="0" t="0" r="r" b="b"/><a:pathLst><a:path w="3657600" h="2286000"><a:moveTo><a:pt x="0" y="1143000"/></a:moveTo><a:arcTo wR="1828800" hR="1143000" stAng="10800000" swAng="10800000"/><a:close/></a:path></a:pathLst></a:custGeom>'),
         "Freeform shape (custGeom) with an arcTo segment"),
        ("shp-hyperlink", sp("rect", "Linked", nv_extra='<a:hlinkClick r:id="" action="ppaction://hlinkshowjump?jump=nextslide"/>'),
         "Rectangle that links to the next slide"),
        ("shp-text-warp", sp("rect", "WordArt", fill="<a:noFill/>", line="<a:ln><a:noFill/></a:ln>",
                             body_pr='<a:bodyPr rtlCol="0" anchor="ctr"><a:prstTxWarp prst="textArchUp"><a:avLst/></a:prstTxWarp></a:bodyPr>'),
         "Text with a WordArt warp (out of scope for DK-20, a data point)"),
    ]
    for pid, shapes, probes_text in probes:
        save("shapes", pid, "pptx", pptx(shapes), probes_text)

    group = (
        '<p:grpSp><p:nvGrpSpPr><p:cNvPr id="10" name="Group 10"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>'
        '<p:grpSpPr><a:xfrm><a:off x="1524000" y="1143000"/><a:ext cx="7315200" cy="2286000"/><a:chOff x="1524000" y="1143000"/><a:chExt cx="7315200" cy="2286000"/></a:xfrm></p:grpSpPr>'
        + sp("rect", "A", spid=11, x=1524000, y=1143000, cx=3200400, cy=2286000)
        + sp("ellipse", "B", spid=12, x=5638800, y=1143000, cx=3200400, cy=2286000)
        + "</p:grpSp>"
    )
    save("shapes", "shp-group", "pptx", pptx(group), "Two shapes in a group")

    png, ext, ctk = picture_bytes("png")
    for geom in ["ellipse", "roundRect"]:
        data = pptx(pic("rId2", geom=geom), slide_rels=[("rId2", "image", f"../media/image1.{ext}")],
                    extra_parts=[(f"ppt/media/image1.{ext}", png)], defaults=[(ext, IMAGE_CT[ctk])])
        save("shapes", f"shp-picture-frame-{geom}", "pptx", data, f"PNG picture cut to a {geom} frame",
             f"fails: shape_geometry (picture frame preset:{geom})")


# ---------------------------------------------------------------- images

DOCX_STYLES = xml_head(f"""<w:styles xmlns:w="{W}"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="Calibri" w:cs="Calibri"/><w:sz w:val="22"/><w:szCs w:val="22"/><w:lang w:val="en-US"/></w:rPr></w:rPrDefault>
<w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="259" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults>
<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/></w:style></w:styles>""")

LOREM = ("This paragraph is here so the picture has text around it. It is plain body text in Calibri, "
         "eleven points, and it runs long enough to wrap onto several lines next to the anchored picture.")


def docx(body, doc_rels=(), extra_parts=(), extra_overrides=(), defaults=()):
    document = xml_head(
        f'<w:document xmlns:w="{W}" xmlns:r="{R}" xmlns:wp="{WP}" xmlns:a="{A}" xmlns:pic="{PIC}" xmlns:c="{C}" xmlns:dgm="{DGM}">'
        f'<w:body>{body}<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr></w:body></w:document>'
    )
    overrides = [
        ("/word/document.xml", "docx"),
        ("/word/styles.xml", "wstyles"),
        ("/docProps/core.xml", "core"),
        ("/docProps/app.xml", "app"),
    ] + list(extra_overrides)
    parts = [
        ("[Content_Types].xml", content_types(overrides, defaults)),
        ("_rels/.rels", rels_xml([("rId1", "doc", "word/document.xml"), ("rId2", "core", "docProps/core.xml"), ("rId3", "app", "docProps/app.xml")])),
        ("docProps/core.xml", core_xml("Sprint 2 probe")),
        ("docProps/app.xml", app_xml()),
        ("word/document.xml", document),
        ("word/_rels/document.xml.rels", rels_xml([("rId1", "styles", "styles.xml")] + list(doc_rels))),
        ("word/styles.xml", DOCX_STYLES),
    ] + list(extra_parts)
    return zip_bytes(parts)


def para(text):
    return f"<w:p><w:r><w:t xml:space=\"preserve\">{text}</w:t></w:r></w:p>"


def docx_graphic_pic(rid, cx, cy, did):
    return (
        f'<a:graphic><a:graphicData uri="{PIC}"><pic:pic><pic:nvPicPr><pic:cNvPr id="{did}" name="Picture {did}"/><pic:cNvPicPr/></pic:nvPicPr>'
        f'<pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>'
        f'<pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic>'
    )


def docx_inline(graphic, cx, cy, did=1, name="Picture"):
    return (
        f'<w:p><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/>'
        f'<wp:effectExtent l="0" t="0" r="0" b="0"/><wp:docPr id="{did}" name="{name} {did}"/><wp:cNvGraphicFramePr/>{graphic}</wp:inline></w:drawing></w:r></w:p>'
    )


def docx_anchor(graphic, cx, cy, did=1):
    return (
        f'<w:p><w:r><w:drawing><wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" relativeHeight="251658240" '
        f'behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/>'
        f'<wp:positionH relativeFrom="margin"><wp:align>left</wp:align></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>'
        f'<wp:extent cx="{cx}" cy="{cy}"/><wp:effectExtent l="0" t="0" r="0" b="0"/><wp:wrapSquare wrapText="bothSides"/>'
        f'<wp:docPr id="{did}" name="Picture {did}"/><wp:cNvGraphicFramePr/>{graphic}</wp:anchor></w:drawing>'
        f'<w:t xml:space="preserve">{LOREM}</w:t></w:r></w:p>'
    )


def xlsx(sheet_extra="", sheet_rels=(), extra_parts=(), extra_overrides=(), defaults=()):
    rows = [["Quarter", "North", "South"], ["Q1", 12, 9], ["Q2", 15, 11], ["Q3", 9, 14], ["Q4", 18, 13]]
    xml_rows = ""
    for r, row in enumerate(rows, start=1):
        cells = ""
        for c, value in enumerate(row):
            ref = "ABC"[c] + str(r)
            if isinstance(value, str):
                cells += f'<c r="{ref}" t="inlineStr"><is><t>{value}</t></is></c>'
            else:
                cells += f'<c r="{ref}"><v>{value}</v></c>'
        xml_rows += f'<row r="{r}">{cells}</row>'
    sheet = xml_head(
        f'<worksheet xmlns="{S}" xmlns:r="{R}"><dimension ref="A1:C5"/><sheetViews><sheetView workbookViewId="0"/></sheetViews>'
        f'<sheetFormatPr defaultRowHeight="15"/><sheetData>{xml_rows}</sheetData>'
        f'<pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>'
        f'<pageSetup orientation="landscape"/>{sheet_extra}</worksheet>'
    )
    workbook = xml_head(f'<workbook xmlns="{S}" xmlns:r="{R}"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>')
    styles = xml_head(
        f'<styleSheet xmlns="{S}"><fonts count="1"><font><sz val="11"/><name val="Calibri"/><family val="2"/></font></fonts>'
        '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
        '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
        '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
        '<cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>'
        '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>'
    )
    overrides = [
        ("/xl/workbook.xml", "workbook"),
        ("/xl/worksheets/sheet1.xml", "sheet"),
        ("/xl/styles.xml", "sstyles"),
        ("/xl/theme/theme1.xml", "theme"),
        ("/docProps/core.xml", "core"),
        ("/docProps/app.xml", "app"),
    ] + list(extra_overrides)
    parts = [
        ("[Content_Types].xml", content_types(overrides, defaults)),
        ("_rels/.rels", rels_xml([("rId1", "doc", "xl/workbook.xml"), ("rId2", "core", "docProps/core.xml"), ("rId3", "app", "docProps/app.xml")])),
        ("docProps/core.xml", core_xml("Sprint 2 probe")),
        ("docProps/app.xml", app_xml()),
        ("xl/workbook.xml", workbook),
        ("xl/_rels/workbook.xml.rels", rels_xml([("rId1", "sheet", "worksheets/sheet1.xml"), ("rId2", "styles", "styles.xml"), ("rId3", "theme", "theme/theme1.xml")])),
        ("xl/styles.xml", styles),
        ("xl/theme/theme1.xml", THEME),
        ("xl/worksheets/sheet1.xml", sheet),
    ]
    if sheet_rels:
        parts.append(("xl/worksheets/_rels/sheet1.xml.rels", rels_xml(list(sheet_rels))))
    parts += list(extra_parts)
    return zip_bytes(parts)


def xlsx_with_drawing(anchor_body, drawing_rels, extra_parts=(), extra_overrides=(), defaults=()):
    drawing = xml_head(
        f'<xdr:wsDr xmlns:xdr="{XDR}" xmlns:a="{A}" xmlns:r="{R}" xmlns:c="{C}" xmlns:dgm="{DGM}">'
        '<xdr:twoCellAnchor editAs="oneCell"><xdr:from><xdr:col>4</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>1</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>'
        '<xdr:to><xdr:col>11</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>18</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to>'
        f"{anchor_body}<xdr:clientData/></xdr:twoCellAnchor></xdr:wsDr>"
    )
    parts = [("xl/drawings/drawing1.xml", drawing), ("xl/drawings/_rels/drawing1.xml.rels", rels_xml(list(drawing_rels)))] + list(extra_parts)
    return xlsx(sheet_extra='<drawing r:id="rId1"/>', sheet_rels=[("rId1", "drawing", "../drawings/drawing1.xml")],
                extra_parts=parts, extra_overrides=[("/xl/drawings/drawing1.xml", "xdrawing")] + list(extra_overrides), defaults=defaults)


def xdr_pic(rid):
    return (
        f'<xdr:pic><xdr:nvPicPr><xdr:cNvPr id="2" name="Picture 1"/><xdr:cNvPicPr><a:picLocks noChangeAspect="1"/></xdr:cNvPicPr></xdr:nvPicPr>'
        f'<xdr:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></xdr:blipFill>'
        '<xdr:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="4572000" cy="3048000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></xdr:spPr></xdr:pic>'
    )


def image_file(placement, kind):
    data, ext, ctk = picture_bytes(kind)
    defaults = [(ext, IMAGE_CT[ctk])]
    cx, cy = 2743200, 1828800
    if placement == "docx-inline":
        return docx(para("Inline picture:") + docx_inline(docx_graphic_pic("rId2", cx, cy, 1), cx, cy),
                    doc_rels=[("rId2", "image", f"media/image1.{ext}")], extra_parts=[(f"word/media/image1.{ext}", data)], defaults=defaults), "docx"
    if placement == "docx-anchor":
        return docx(docx_anchor(docx_graphic_pic("rId2", cx, cy, 1), cx, cy) + para(LOREM),
                    doc_rels=[("rId2", "image", f"media/image1.{ext}")], extra_parts=[(f"word/media/image1.{ext}", data)], defaults=defaults), "docx"
    slide_rels = [("rId2", "image", f"../media/image1.{ext}")]
    media = [(f"ppt/media/image1.{ext}", data)]
    if placement == "pptx-pic":
        return pptx(pic("rId2"), slide_rels=slide_rels, extra_parts=media, defaults=defaults), "pptx"
    if placement == "pptx-fill":
        fill = '<a:blipFill><a:blip r:embed="rId2"/><a:stretch><a:fillRect/></a:stretch></a:blipFill>'
        return pptx(sp("rect", "", fill=fill), slide_rels=slide_rels, extra_parts=media, defaults=defaults), "pptx"
    if placement == "pptx-bg":
        bg = '<p:bg><p:bgPr><a:blipFill><a:blip r:embed="rId2"/><a:stretch><a:fillRect/></a:stretch></a:blipFill><a:effectLst/></p:bgPr></p:bg>'
        return pptx(sp("rect", "Text over background", cx=4572000, cy=914400), slide_rels=slide_rels, extra_parts=media, defaults=defaults, bg=bg), "pptx"
    if placement == "xlsx-pic":
        return xlsx_with_drawing(xdr_pic("rId1"), [("rId1", "image", f"../media/image1.{ext}")],
                                 extra_parts=[(f"xl/media/image1.{ext}", data)], defaults=defaults), "xlsx"
    raise ValueError(placement)


def make_images():
    pics_folder = os.path.join(OUT, "images", "pictures")
    os.makedirs(pics_folder, exist_ok=True)
    kinds = ["gif", "gif-transparent", "gif-animated", "tif-none", "tif-lzw", "tif-deflate", "tif-packbits", "tif-jpeg",
             "tif-g4", "tif-gray", "tif-gray16", "tif-palette", "tif-cmyk", "tif-rgba", "tif-multipage"]
    for kind in kinds + ["png", "jpeg"]:
        data, ext, _ = picture_bytes(kind)
        with open(os.path.join(pics_folder, f"{kind}.{ext}"), "wb") as fh:
            fh.write(data)
    pictures = []
    for name, data, probes in decode_pictures():
        with open(os.path.join(pics_folder, name), "wb") as fh:
            fh.write(data)
        pictures.append({"path": f"images/pictures/{name}", "probes": probes, "sha256": hashlib.sha256(data).hexdigest()})
    with open(os.path.join(pics_folder, "pictures.json"), "w") as fh:
        json.dump(pictures, fh, indent=1)
    describe = {
        "gif": "static GIF, 16 colours", "gif-transparent": "GIF with a transparent background",
        "gif-animated": "animated GIF, 3 frames", "tif-none": "TIFF, RGB, no compression", "tif-lzw": "TIFF, RGB, LZW",
        "tif-deflate": "TIFF, RGB, Deflate", "tif-packbits": "TIFF, RGB, PackBits", "tif-jpeg": "TIFF, RGB, JPEG-compressed",
        "tif-g4": "TIFF, black and white, CCITT Group 4 (scanned-document style)", "tif-gray": "TIFF, 8-bit grey, LZW",
        "tif-gray16": "TIFF, 16-bit grey", "tif-palette": "TIFF, palette colour, LZW", "tif-cmyk": "TIFF, CMYK, LZW",
        "tif-rgba": "TIFF, RGB with alpha, LZW", "tif-multipage": "TIFF with 2 pages", "png": "PNG (control)", "jpeg": "JPEG (control)",
    }
    for kind in kinds:
        data, ext = image_file("docx-inline", kind)
        save("images", f"img-docx-inline-{kind}", ext, data, f"Word inline picture: {describe[kind]}",
             "fails: unsupported_image_encoding", {"picture": kind, "placement": "docx-inline"})
    for placement in ["docx-anchor", "pptx-pic", "pptx-fill", "pptx-bg", "xlsx-pic"]:
        for kind in ["gif", "tif-lzw"]:
            data, ext = image_file(placement, kind)
            save("images", f"img-{placement}-{kind}", ext, data, f"{placement} picture: {describe[kind]}",
                 "fails: unsupported_image_encoding", {"picture": kind, "placement": placement})
    for placement in ["docx-inline", "docx-anchor", "pptx-pic", "pptx-fill", "pptx-bg", "xlsx-pic"]:
        data, ext = image_file(placement, "png")
        save("controls", f"ctl-{placement}-png", ext, data, f"Control: {placement} picture as PNG (must convert)", "converts",
             {"picture": "png", "placement": placement})
    data, ext = image_file("pptx-pic", "jpeg")
    save("controls", "ctl-pptx-pic-jpeg", ext, data, "Control: PowerPoint picture as JPEG (must convert)", "converts")
    data, ext = image_file("docx-inline", "tif-as-png")
    save("images", "img-docx-inline-tif-labelled-png", ext, data, "TIFF bytes stored as image1.png with a PNG content type",
         "fails today and must keep failing (declared type and real bytes differ)")


# ---------------------------------------------------------------- charts

CATS = ["Q1", "Q2", "Q3", "Q4"]
SERIES = [("North", [12, 15, 9, 18]), ("South", [9, 11, 14, 13])]


def str_cache(values):
    pts = "".join(f'<c:pt idx="{i}"><c:v>{v}</c:v></c:pt>' for i, v in enumerate(values))
    return f'<c:strCache><c:ptCount val="{len(values)}"/>{pts}</c:strCache>'


def num_cache(values, fmt="General"):
    pts = "".join(f'<c:pt idx="{i}"><c:v>{v}</c:v></c:pt>' for i, v in enumerate(values))
    return f'<c:numCache><c:formatCode>{fmt}</c:formatCode><c:ptCount val="{len(values)}"/>{pts}</c:numCache>'


OFFICE_TXPR = (
    '<c:txPr><a:bodyPr rot="-60000000" spcFirstLastPara="1" vertOverflow="ellipsis" vert="horz" wrap="square" anchor="ctr" anchorCtr="1"/>'
    '<a:lstStyle/><a:p><a:pPr><a:defRPr sz="1197" b="0" i="0" u="none" strike="noStrike" kern="1200" baseline="0">'
    '<a:solidFill><a:schemeClr val="tx1"><a:lumMod val="65000"/><a:lumOff val="35000"/></a:schemeClr></a:solidFill>'
    '<a:latin typeface="+mn-lt"/><a:ea typeface="+mn-ea"/><a:cs typeface="+mn-cs"/></a:defRPr></a:pPr><a:endParaRPr lang="en-US"/></a:p></c:txPr>'
)
OFFICE_AXIS_LINE = ('<c:spPr><a:noFill/><a:ln w="9525" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1">'
                    '<a:lumMod val="15000"/><a:lumOff val="85000"/></a:schemeClr></a:solidFill><a:round/></a:ln><a:effectLst/></c:spPr>')
OFFICE_NOFILL = '<c:spPr><a:noFill/><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr>'
OFFICE_GRID = ('<c:majorGridlines><c:spPr><a:ln w="9525" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1">'
               '<a:lumMod val="15000"/><a:lumOff val="85000"/></a:schemeClr></a:solidFill><a:round/></a:ln><a:effectLst/></c:spPr></c:majorGridlines>')
OFFICE_DLBLS = ('<c:dLbls><c:showLegendKey val="0"/><c:showVal val="0"/><c:showCatName val="0"/><c:showSerName val="0"/>'
                '<c:showPercent val="0"/><c:showBubbleSize val="0"/></c:dLbls>')
OFFICE_HEADER = ('<c:date1904 val="0"/><c:lang val="en-US"/><c:roundedCorners val="0"/>'
                 f'<mc:AlternateContent xmlns:mc="{MC}"><mc:Choice Requires="c14" xmlns:c14="http://schemas.microsoft.com/office/drawing/2007/8/2/chart">'
                 '<c14:style val="102"/></mc:Choice><mc:Fallback><c:style val="2"/></mc:Fallback></mc:AlternateContent>')
OFFICE_TITLE = ('<c:title><c:overlay val="0"/>' + OFFICE_NOFILL +
                '<c:txPr><a:bodyPr rot="0" spcFirstLastPara="1" vertOverflow="ellipsis" vert="horz" wrap="square" anchor="ctr" anchorCtr="1"/>'
                '<a:lstStyle/><a:p><a:pPr><a:defRPr sz="1862" b="0" i="0" u="none" strike="noStrike" kern="1200" spc="0" baseline="0">'
                '<a:solidFill><a:schemeClr val="tx1"><a:lumMod val="65000"/><a:lumOff val="35000"/></a:schemeClr></a:solidFill>'
                '<a:latin typeface="+mn-lt"/><a:ea typeface="+mn-ea"/><a:cs typeface="+mn-cs"/></a:defRPr></a:pPr><a:endParaRPr lang="en-US"/></a:p></c:txPr></c:title>'
                '<c:autoTitleDeleted val="0"/>')


def series_xml(i, name, values, family, office, cats=CATS, extra="", xvals=None, bubble=None):
    accents = ["accent1", "accent2", "accent3", "accent4"]
    sppr = ""
    if office:
        if family in ("line", "scatter", "radar"):
            sppr = (f'<c:spPr><a:ln w="28575" cap="rnd"><a:solidFill><a:schemeClr val="{accents[i]}"/></a:solidFill><a:round/></a:ln>'
                    '<a:effectLst/></c:spPr><c:marker><c:symbol val="none"/></c:marker>')
        else:
            sppr = (f'<c:spPr><a:solidFill><a:schemeClr val="{accents[i]}"/></a:solidFill><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr>')
            if family == "pie":
                sppr = ('<c:spPr><a:ln w="19050"><a:solidFill><a:schemeClr val="lt1"/></a:solidFill></a:ln><a:effectLst/></c:spPr>')
    col = "BCD"[i]
    head = (f'<c:idx val="{i}"/><c:order val="{i}"/><c:tx><c:strRef><c:f>Sheet1!${col}$1</c:f>{str_cache([name])}</c:strRef></c:tx>{sppr}')
    if family == "bar" and office:
        head += '<c:invertIfNegative val="0"/>'
    if family in ("scatter", "bubble"):
        xs = xvals or [1, 2, 3, 4]
        body = (f'<c:xVal><c:numRef><c:f>Sheet1!$A$2:$A$5</c:f>{num_cache(xs)}</c:numRef></c:xVal>'
                f'<c:yVal><c:numRef><c:f>Sheet1!${col}$2:${col}$5</c:f>{num_cache(values)}</c:numRef></c:yVal>')
        if family == "bubble":
            body += f'<c:bubbleSize><c:numRef><c:f>Sheet1!$D$2:$D$5</c:f>{num_cache(bubble or [3, 5, 2, 4])}</c:numRef></c:bubbleSize><c:bubble3D val="0"/>'
        if family == "scatter":
            body += '<c:smooth val="0"/>'
    else:
        body = (f'<c:cat><c:strRef><c:f>Sheet1!$A$2:$A${len(cats) + 1}</c:f>{str_cache(cats)}</c:strRef></c:cat>'
                f'<c:val><c:numRef><c:f>Sheet1!${col}$2:${col}${len(cats) + 1}</c:f>{num_cache(values)}</c:numRef></c:val>')
        if family == "line":
            body += '<c:smooth val="0"/>'
    if office:
        body += ('<c:extLst><c:ext uri="{C3380CC4-5D6E-409C-BE32-E72D297353CC}" xmlns:c16="http://schemas.microsoft.com/office/drawing/2014/chart">'
                 f'<c16:uniqueId val="{{0000000{i}-0000-0000-0000-000000000000}}"/></c:ext></c:extLst>')
    return f"<c:ser>{head}{extra}{body}</c:ser>"


def axes(office, cat_kind="catAx", ax_ids=("111", "222"), val_extra="", cat_extra="", val_scaling="", hide=False):
    a, b = ax_ids
    if hide:
        return ""
    if office:
        cat = (f'<c:{cat_kind}><c:axId val="{a}"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/>'
               '<c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="none"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/>'
               f'{OFFICE_AXIS_LINE}{OFFICE_TXPR}<c:crossAx val="{b}"/><c:crosses val="autoZero"/>'
               + ('<c:auto val="1"/><c:lblAlgn val="ctr"/><c:lblOffset val="100"/><c:noMultiLvlLbl val="0"/>' if cat_kind == "catAx" else '<c:crossBetween val="midCat"/>')
               + f'{cat_extra}</c:{cat_kind}>')
        val = (f'<c:valAx><c:axId val="{b}"/><c:scaling><c:orientation val="minMax"/>{val_scaling}</c:scaling><c:delete val="0"/><c:axPos val="l"/>{OFFICE_GRID}'
               '<c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="none"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/>'
               f'{OFFICE_NOFILL}{OFFICE_TXPR}<c:crossAx val="{a}"/><c:crosses val="autoZero"/><c:crossBetween val="between"/>{val_extra}</c:valAx>')
        return cat + val
    cat = (f'<c:{cat_kind}><c:axId val="{a}"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/>'
           f'<c:crossAx val="{b}"/>{cat_extra}</c:{cat_kind}>')
    val = (f'<c:valAx><c:axId val="{b}"/><c:scaling><c:orientation val="minMax"/>{val_scaling}</c:scaling><c:delete val="0"/><c:axPos val="l"/>'
           f'<c:majorGridlines/><c:numFmt formatCode="General" sourceLinked="1"/><c:crossAx val="{a}"/>{val_extra}</c:valAx>')
    return cat + val


def chart_xml(kind, office=False, opts=None):
    """Builds a chartSpace. kind names the chart family; opts adds one feature."""
    opts = opts or {}
    series = opts.get("series", SERIES)
    ax = '<c:axId val="111"/><c:axId val="222"/>'
    fam_extra = OFFICE_DLBLS if office else ""
    plot_inner = ""
    axes_xml = ""
    ser_extra = opts.get("ser_extra", "")
    cats = opts.get("cats", CATS)

    def sers(family, items=None, start=0):
        items = items if items is not None else series
        return "".join(series_xml(start + i, n, v, family, office, cats=cats, extra=ser_extra) for i, (n, v) in enumerate(items))

    if kind in ("col", "bar", "col-stacked", "col-percent"):
        bar_dir = "bar" if kind == "bar" else "col"
        grouping = {"col-stacked": "stacked", "col-percent": "percentStacked"}.get(kind, "clustered")
        overlap = '<c:overlap val="100"/>' if grouping != "clustered" else ('<c:overlap val="-27"/>' if office else "")
        gap = '<c:gapWidth val="219"/>' if office else '<c:gapWidth val="150"/>'
        plot_inner = (f'<c:barChart><c:barDir val="{bar_dir}"/><c:grouping val="{grouping}"/><c:varyColors val="{opts.get("vary", "0")}"/>'
                      f'{sers("bar")}{fam_extra}{opts.get("fam_extra", "")}{gap}{overlap}{ax}</c:barChart>')
        axes_xml = axes(office, val_extra=opts.get("val_extra", ""), cat_extra=opts.get("cat_extra", ""), val_scaling=opts.get("val_scaling", ""))
        if kind == "bar":
            axes_xml = axes_xml.replace('<c:axPos val="b"/>', '<c:axPos val="l"/>', 1).replace('<c:axPos val="l"/><c:majorGridlines', '<c:axPos val="b"/><c:majorGridlines', 1)
    elif kind in ("line", "line-markers"):
        marker = '<c:marker val="1"/>' if kind == "line-markers" else ""
        plot_inner = (f'<c:lineChart><c:grouping val="standard"/><c:varyColors val="0"/>{sers("line")}{fam_extra}{opts.get("fam_extra", "")}{marker}{ax}</c:lineChart>')
        axes_xml = axes(office, val_extra=opts.get("val_extra", ""), val_scaling=opts.get("val_scaling", ""))
    elif kind in ("pie", "doughnut"):
        one = series[:1]
        tag = "pieChart" if kind == "pie" else "doughnutChart"
        first = '<c:firstSliceAng val="0"/>' if office else opts.get("first_slice", "")
        hole = '<c:holeSize val="75"/>' if kind == "doughnut" else ""
        pie_dlbls = OFFICE_DLBLS if office else ""
        plot_inner = f'<c:{tag}><c:varyColors val="1"/>{sers("pie", one)}{pie_dlbls}{opts.get("fam_extra", "")}{first}{hole}</c:{tag}>'
        axes_xml = ""
    elif kind in ("area", "area-stacked"):
        grouping = "stacked" if kind == "area-stacked" else "standard"
        plot_inner = f'<c:areaChart><c:grouping val="{grouping}"/><c:varyColors val="0"/>{sers("area")}{fam_extra}{ax}</c:areaChart>'
        axes_xml = axes(office)
    elif kind == "scatter":
        style = opts.get("scatter_style", "lineMarker")
        plot_inner = f'<c:scatterChart><c:scatterStyle val="{style}"/><c:varyColors val="0"/>{sers("scatter")}{fam_extra}{ax}</c:scatterChart>'
        axes_xml = axes(office, cat_kind="valAx", ax_ids=("111", "222")).replace('<c:valAx><c:axId val="111"/>', '<c:valAx><c:axId val="111"/>', 1)
    elif kind == "bubble":
        plot_inner = f'<c:bubbleChart><c:varyColors val="0"/>{sers("bubble")}<c:bubbleScale val="100"/><c:showNegBubbles val="0"/>{ax}</c:bubbleChart>'
        axes_xml = axes(False, cat_kind="valAx")
    elif kind == "radar":
        plot_inner = f'<c:radarChart><c:radarStyle val="marker"/><c:varyColors val="0"/>{sers("radar")}{ax}</c:radarChart>'
        axes_xml = axes(False)
    elif kind == "stock":
        hlc = [("High", [20, 22, 19, 25]), ("Low", [10, 12, 8, 14]), ("Close", [15, 18, 12, 20])]
        plot_inner = f'<c:stockChart>{sers("line", hlc)}<c:hiLowLines/>{ax}</c:stockChart>'
        axes_xml = axes(False)
    elif kind in ("combo", "combo-secondary"):
        bar = (f'<c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>{sers("bar", series[:1])}'
               f'<c:gapWidth val="150"/>{ax}</c:barChart>')
        line_ax = '<c:axId val="333"/><c:axId val="444"/>' if kind == "combo-secondary" else ax
        line = f'<c:lineChart><c:grouping val="standard"/><c:varyColors val="0"/>{sers("line", series[1:], start=1)}<c:marker val="1"/>{line_ax}</c:lineChart>'
        plot_inner = bar + line
        axes_xml = axes(False)
        if kind == "combo-secondary":
            axes_xml += ('<c:catAx><c:axId val="333"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="1"/><c:axPos val="b"/><c:crossAx val="444"/></c:catAx>'
                         '<c:valAx><c:axId val="444"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="r"/><c:crossAx val="333"/><c:crosses val="max"/></c:valAx>')
    elif kind == "bar3d":
        plot_inner = (f'<c:bar3DChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>{sers("bar")}'
                      f'<c:gapWidth val="150"/><c:shape val="box"/>{ax}<c:axId val="0"/></c:bar3DChart>')
        axes_xml = axes(False)
    elif kind == "pie3d":
        plot_inner = f'<c:pie3DChart><c:varyColors val="1"/>{sers("pie", series[:1])}</c:pie3DChart>'
        axes_xml = ""
    elif kind == "surface":
        plot_inner = f'<c:surfaceChart><c:wireframe val="0"/>{sers("line")}{ax}<c:axId val="0"/></c:surfaceChart>'
        axes_xml = axes(False)
    else:
        raise ValueError(kind)

    title = ""
    if office:
        title = OFFICE_TITLE
    elif "title" in opts:
        title = opts["title"]
    legend_pos = opts.get("legend", "b" if office else "r")
    legend = ""
    if legend_pos:
        legend = f'<c:legend><c:legendPos val="{legend_pos}"/>{opts.get("legend_extra", "")}<c:overlay val="0"/>'
        if office:
            legend += OFFICE_NOFILL + OFFICE_TXPR
        legend += "</c:legend>"
    plot_sppr = OFFICE_NOFILL if office else ""
    plot_vis = '<c:plotVisOnly val="1"/><c:dispBlanksAs val="gap"/>' if office else ""
    head = OFFICE_HEADER if office else opts.get("header", "")
    space_sppr = ""
    if office:
        space_sppr = ('<c:spPr><a:solidFill><a:schemeClr val="bg1"/></a:solidFill><a:ln w="9525" cap="flat" cmpd="sng" algn="ctr"><a:solidFill>'
                      '<a:schemeClr val="tx1"><a:lumMod val="15000"/><a:lumOff val="85000"/></a:schemeClr></a:solidFill><a:round/></a:ln><a:effectLst/></c:spPr>'
                      '<c:txPr><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:defRPr/></a:pPr><a:endParaRPr lang="en-US"/></a:p></c:txPr>'
                      '<c:externalData r:id="rId1"><c:autoUpdate val="0"/></c:externalData>')
    space_sppr += opts.get("space_extra", "")
    return xml_head(
        f'<c:chartSpace xmlns:c="{C}" xmlns:a="{A}" xmlns:r="{R}">{head}<c:chart>{title}{opts.get("chart_head", "")}'
        f'<c:plotArea><c:layout/>{plot_inner}{axes_xml}{plot_sppr}</c:plotArea>{legend}{plot_vis}</c:chart>{space_sppr}</c:chartSpace>'
    )


def tiny_workbook():
    """A small embedded workbook, as Office keeps one inside every chart."""
    return xlsx()


def chart_file(fmt, chart, office):
    """Wraps one chart part into a PowerPoint, Word or Excel file."""
    chart_parts = []
    chart_rels = []
    defaults = []
    if office:
        chart_rels = [("rId1", "package", "../embeddings/Microsoft_Excel_Worksheet.xlsx")]
        defaults = [("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")]
    if fmt == "pptx":
        frame = ('<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="Chart 3"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>'
                 '<p:xfrm><a:off x="1524000" y="762000"/><a:ext cx="9144000" cy="5334000"/></p:xfrm><a:graphic>'
                 f'<a:graphicData uri="{C}"><c:chart xmlns:c="{C}" r:id="rId2"/></a:graphicData></a:graphic></p:graphicFrame>')
        chart_parts = [("ppt/charts/chart1.xml", chart)]
        if office:
            chart_parts += [("ppt/charts/_rels/chart1.xml.rels", rels_xml(chart_rels)), ("ppt/embeddings/Microsoft_Excel_Worksheet.xlsx", tiny_workbook())]
        return pptx(frame, slide_rels=[("rId2", "chart", "../charts/chart1.xml")], extra_parts=chart_parts,
                    extra_overrides=[("/ppt/charts/chart1.xml", "chart")], defaults=defaults)
    if fmt == "docx":
        cx, cy = 5486400, 3200400
        graphic = f'<a:graphic><a:graphicData uri="{C}"><c:chart r:id="rId2"/></a:graphicData></a:graphic>'
        chart_parts = [("word/charts/chart1.xml", chart)]
        if office:
            chart_parts += [("word/charts/_rels/chart1.xml.rels", rels_xml(chart_rels)), ("word/embeddings/Microsoft_Excel_Worksheet.xlsx", tiny_workbook())]
        return docx(para("Chart:") + docx_inline(graphic, cx, cy, 1, "Chart"), doc_rels=[("rId2", "chart", "charts/chart1.xml")],
                    extra_parts=chart_parts, extra_overrides=[("/word/charts/chart1.xml", "chart")], defaults=defaults)
    if fmt == "xlsx":
        frame = ('<xdr:graphicFrame macro=""><xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Chart 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr>'
                 '<xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm><a:graphic>'
                 f'<a:graphicData uri="{C}"><c:chart r:id="rId1"/></a:graphicData></a:graphic></xdr:graphicFrame>')
        chart_parts = [("xl/charts/chart1.xml", chart)]
        if office:
            chart_parts += [("xl/charts/_rels/chart1.xml.rels", rels_xml(chart_rels)), ("xl/embeddings/Microsoft_Excel_Worksheet.xlsx", tiny_workbook())]
        return xlsx_with_drawing(frame, [("rId1", "chart", "../charts/chart1.xml")], extra_parts=chart_parts,
                                 extra_overrides=[("/xl/charts/chart1.xml", "chart")], defaults=defaults)
    raise ValueError(fmt)


def make_charts():
    supported = ["col", "bar", "col-stacked", "col-percent", "line", "line-markers", "pie", "doughnut", "area", "area-stacked", "scatter"]
    unsupported = ["bubble", "radar", "stock", "combo", "combo-secondary", "bar3d", "pie3d", "surface"]
    names = {
        "col": "clustered column", "bar": "clustered bar (horizontal)", "col-stacked": "stacked column",
        "col-percent": "100% stacked column", "line": "line", "line-markers": "line with markers", "pie": "pie",
        "doughnut": "doughnut", "area": "area", "area-stacked": "stacked area", "scatter": "scatter",
        "bubble": "bubble", "radar": "radar", "stock": "stock (high-low-close)", "combo": "combo: column + line",
        "combo-secondary": "combo: column + line on a second axis", "bar3d": "3D column", "pie3d": "3D pie", "surface": "surface",
    }
    for fmt in ["pptx", "docx", "xlsx"]:
        for kind in supported + unsupported:
            note = "converts" if kind in supported else "fails: chart"
            save("charts", f"chart-{fmt}-plain-{kind}", fmt, chart_file(fmt, chart_xml(kind), False),
                 f"{fmt} {names[kind]} chart, plain: cached data only, no styling", note, {"chart": kind, "style": "plain"})
        for kind in supported:
            save("charts", f"chart-{fmt}-office-{kind}", fmt, chart_file(fmt, chart_xml(kind, office=True), True),
                 f"{fmt} {names[kind]} chart with the XML Office writes for a default chart (text and line styling, data-label block, embedded workbook)",
                 "fails: chart (Office's default styling)", {"chart": kind, "style": "office-default"})

    # One Office default feature at a time, on a plain clustered column (or pie / line where the feature belongs there).
    rich_plain = '<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Sales by quarter</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title>'
    rich_office = ('<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:defRPr/></a:pPr><a:r><a:rPr lang="en-US"/><a:t>Sales by quarter</a:t></a:r></a:p>'
                   '</c:rich></c:tx><c:overlay val="0"/></c:title>')
    axis_title = '<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Units</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title>'
    options = [
        ("header", "col", {"header": OFFICE_HEADER}, "Office's chart header (date1904, lang, roundedCorners, style)"),
        ("title-plain", "col", {"title": rich_plain}, "Chart title with plain text"),
        ("title-office-run", "col", {"title": rich_office}, "Chart title whose run carries a:rPr lang, as Office writes"),
        ("axis-title", "col", {"val_extra": axis_title}, "Value-axis title"),
        ("txpr-axis", "col", {"val_extra": OFFICE_TXPR}, "Axis text formatting (txPr), as Office writes on every axis"),
        ("sppr-axis", "col", {"val_extra": OFFICE_AXIS_LINE}, "Axis line formatting (spPr)"),
        ("sppr-plotarea", "col", {"space_extra": ""}, "Plot area fill (spPr)"),
        ("sppr-series-office", "col", {"ser_extra": ""}, "Series fill as Office writes it: solidFill + ln noFill + empty effectLst"),
        ("dlbls-office-block", "col", {"fam_extra": OFFICE_DLBLS}, "The data-label block Office writes even when labels are off (all val=0)"),
        ("dlbls-values", "col", {"fam_extra": '<c:dLbls><c:showVal val="1"/></c:dLbls>'}, "Data labels showing values"),
        ("dlbls-pie-percent", "pie", {"fam_extra": '<c:dLbls><c:showCatName val="1"/><c:showPercent val="1"/></c:dLbls>'}, "Pie labels with category and percent"),
        ("first-slice-angle", "pie", {"first_slice": '<c:firstSliceAng val="0"/>'}, "Pie with firstSliceAng=0, which Office writes on every pie"),
        ("negative-values", "col", {"series": [("North", [12, -5, 9, 18]), ("South", [-3, 11, 14, 13])]}, "Column chart with negative values"),
        ("negative-line", "line", {"series": [("North", [12, -5, 9, 18])]}, "Line chart with a negative value"),
        ("smoothed-line", "line", {"ser_extra": ""}, "Smoothed line (c:smooth=1)"),
        ("legend-bottom", "col", {"legend": "b"}, "Legend at the bottom"),
        ("legend-top-right", "col", {"legend": "tr"}, "Legend at the top right"),
        ("legend-overlay", "col", {"legend": "r", "legend_extra": ""}, "Legend drawn over the plot (overlay=1)"),
        ("no-legend", "col", {"legend": ""}, "No legend"),
        ("axis-min-max", "col", {"val_scaling": '<c:max val="20"/><c:min val="5"/>'}, "Fixed value-axis minimum and maximum"),
        ("axis-major-unit", "col", {"val_extra": '<c:majorUnit val="5"/>'}, "Fixed major unit on the value axis"),
        ("axis-log", "col", {"val_scaling": '<c:logBase val="10"/>'}, "Logarithmic value axis"),
        ("axis-reversed", "col", {}, "Reversed category axis (orientation maxMin)"),
        ("number-format-percent", "col-percent", {"val_extra": ""}, "Value axis in percent (numFmt 0%)"),
        ("number-format-currency", "col", {"val_extra": ""}, "Value axis in dollars (numFmt $#,##0)"),
        ("vary-colors", "col", {"vary": "1"}, "Column chart with varyColors=1"),
        ("point-colours", "col", {"ser_extra": '<c:dPt><c:idx val="1"/><c:invertIfNegative val="0"/><c:bubble3D val="0"/><c:spPr><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></c:spPr></c:dPt>'}, "One bar with its own colour (dPt)"),
        ("trendline", "line", {"ser_extra": '<c:trendline><c:trendlineType val="linear"/></c:trendline>'}, "Line chart with a linear trendline"),
        ("pie-explosion", "pie", {"ser_extra": '<c:explosion val="10"/>'}, "Pie with an exploded slice"),
        ("scatter-smooth", "scatter", {"scatter_style": "smoothMarker"}, "Scatter with smoothed lines"),
        ("date-axis", "line", {}, "Line chart with a date category axis (dateAx)"),
        ("many-categories", "col", {"cats": [f"W{i}" for i in range(1, 25)], "series": [("North", [5 + (i * 7) % 13 for i in range(24)])]}, "Column chart with 24 categories (label crowding)"),
    ]
    for pid, kind, opt, text in options:
        xml = chart_xml(kind, opts=opt)
        if pid == "sppr-plotarea":
            xml = xml.replace("</c:plotArea>", '<c:spPr><a:noFill/><a:ln><a:noFill/></a:ln></c:spPr></c:plotArea>')
        if pid == "sppr-series-office":
            xml = xml.replace('</c:strRef></c:tx>', '</c:strRef></c:tx><c:spPr><a:solidFill><a:schemeClr val="accent1"/></a:solidFill><a:ln><a:noFill/></a:ln><a:effectLst/></c:spPr>', 1)
        if pid == "smoothed-line":
            xml = xml.replace('<c:smooth val="0"/>', '<c:smooth val="1"/>')
        if pid == "legend-overlay":
            xml = xml.replace('<c:overlay val="0"/></c:legend>', '<c:overlay val="1"/></c:legend>')
        if pid == "axis-reversed":
            xml = xml.replace('<c:catAx><c:axId val="111"/><c:scaling><c:orientation val="minMax"/>', '<c:catAx><c:axId val="111"/><c:scaling><c:orientation val="maxMin"/>', 1)
        if pid == "number-format-percent":
            xml = xml.replace('<c:valAx><c:axId val="222"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="l"/><c:majorGridlines/><c:numFmt formatCode="General" sourceLinked="1"/>',
                              '<c:valAx><c:axId val="222"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="l"/><c:majorGridlines/><c:numFmt formatCode="0%" sourceLinked="0"/>')
        if pid == "number-format-currency":
            xml = xml.replace('<c:numFmt formatCode="General" sourceLinked="1"/><c:crossAx val="111"/>', '<c:numFmt formatCode="&quot;$&quot;#,##0" sourceLinked="0"/><c:crossAx val="111"/>')
        if pid == "date-axis":
            xml = xml.replace('<c:catAx>', '<c:dateAx>').replace('</c:catAx>', '<c:baseTimeUnit val="months"/></c:dateAx>')
        save("charts", f"chart-pptx-option-{pid}", "pptx", chart_file("pptx", xml, False), f"PowerPoint chart option: {text}", None,
             {"chart": kind, "style": "plain+option", "option": pid})
    frame = ('<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="Chart 3"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>'
             '<p:xfrm><a:off x="1524000" y="762000"/><a:ext cx="9144000" cy="5334000"/></p:xfrm><a:graphic>'
             f'<a:graphicData uri="{C}"><c:chart xmlns:c="{C}" r:id="rId2"/></a:graphicData></a:graphic></p:graphicFrame>')
    data = pptx(frame, slide_rels=[("rId2", "chart", "../charts/chart1.xml")], extra_parts=[("ppt/charts/chart1.xml", chart_xml("col"))],
                extra_overrides=[("/ppt/charts/chart1.xml", "chart")], title=False)
    save("charts", "chart-pptx-only-text-is-in-chart", "pptx", data,
         "Plain column chart on a slide with no other text: the engine asks for no font, so chart text has none", None,
         {"chart": "col", "style": "plain", "option": "no-other-text"})


# ---------------------------------------------------------------- SmartArt

def dgm_parts(prefix, shapes, host_rel_for_drawing, data_rel_for_drawing, with_drawing=True, rid="rIdDrawing"):
    """SmartArt parts: data, layout, quick style, colours and the saved drawing Office keeps."""
    ext = (f'<dgm:extLst><a:ext xmlns:a="{A}" uri="http://schemas.microsoft.com/office/drawing/2008/diagram">'
           f'<dsp:dataModelExt xmlns:dsp="{DSP}" relId="{rid}" minVer="http://schemas.openxmlformats.org/drawingml/2006/diagram"/></a:ext></dgm:extLst>') if with_drawing else ""
    pts = "".join(f'<dgm:pt modelId="{{1000000{i}-0000-0000-0000-000000000000}}"><dgm:prSet phldrT="[Text]"/><dgm:spPr/><dgm:t><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Step {i}</a:t></a:r></a:p></dgm:t></dgm:pt>' for i in range(1, 4))
    data = xml_head(
        f'<dgm:dataModel xmlns:dgm="{DGM}" xmlns:a="{A}" xmlns:r="{R}"><dgm:ptLst><dgm:pt modelId="{{00000000-0000-0000-0000-000000000000}}" type="doc">'
        f'<dgm:prSet loTypeId="urn:microsoft.com/office/officeart/2005/8/layout/default"/><dgm:spPr/><dgm:t><a:bodyPr/><a:lstStyle/><a:p><a:endParaRPr lang="en-US"/></a:p></dgm:t></dgm:pt>{pts}</dgm:ptLst>'
        f'<dgm:cxnLst/><dgm:bg/><dgm:whole/>{ext}</dgm:dataModel>'
    )
    layout = xml_head(f'<dgm:layoutDef xmlns:dgm="{DGM}" xmlns:a="{A}" uniqueId="urn:microsoft.com/office/officeart/2005/8/layout/default"><dgm:title val=""/><dgm:desc val=""/><dgm:layoutNode name="diagram"/></dgm:layoutDef>')
    style = xml_head(f'<dgm:styleDef xmlns:dgm="{DGM}" xmlns:a="{A}" uniqueId="urn:microsoft.com/office/officeart/2005/8/quickstyle/simple1"><dgm:title val=""/><dgm:desc val=""/></dgm:styleDef>')
    colours = xml_head(f'<dgm:colorsDef xmlns:dgm="{DGM}" xmlns:a="{A}" uniqueId="urn:microsoft.com/office/officeart/2005/8/colors/accent1_2"><dgm:title val=""/><dgm:desc val=""/></dgm:colorsDef>')
    drawing = xml_head(
        f'<dsp:drawing xmlns:dgm="{DGM}" xmlns:dsp="{DSP}" xmlns:a="{A}"><dsp:spTree><dsp:nvGrpSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvGrpSpPr/></dsp:nvGrpSpPr><dsp:grpSpPr/>{shapes}</dsp:spTree></dsp:drawing>'
    )
    parts = [(f"{prefix}/diagrams/data1.xml", data), (f"{prefix}/diagrams/layout1.xml", layout),
             (f"{prefix}/diagrams/quickStyle1.xml", style), (f"{prefix}/diagrams/colors1.xml", colours)]
    overrides = [(f"/{prefix}/diagrams/data1.xml", "dgmData"), (f"/{prefix}/diagrams/layout1.xml", "dgmLayout"),
                 (f"/{prefix}/diagrams/quickStyle1.xml", "dgmStyle"), (f"/{prefix}/diagrams/colors1.xml", "dgmColors")]
    if with_drawing:
        parts.append((f"{prefix}/diagrams/drawing1.xml", drawing))
        overrides.append((f"/{prefix}/diagrams/drawing1.xml", "dgmDrawing"))
        if data_rel_for_drawing:
            parts.append((f"{prefix}/diagrams/_rels/data1.xml.rels", rels_xml([(rid, "dgmDrawing", "drawing1.xml")])))
    return parts, overrides


def dsp_shape(i, x, y, cx, cy, preset, text, office, run_props="", extra_paras=""):
    if office:
        fill = ('<a:solidFill><a:schemeClr val="accent1"><a:hueOff val="0"/><a:satOff val="0"/><a:lumOff val="0"/><a:alphaOff val="0"/></a:schemeClr></a:solidFill>'
                '<a:ln w="12700" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="lt1"><a:hueOff val="0"/><a:satOff val="0"/><a:lumOff val="0"/><a:alphaOff val="0"/></a:schemeClr></a:solidFill>'
                '<a:prstDash val="solid"/><a:miter lim="800000"/></a:ln><a:effectLst/>')
        style = ('<dsp:style><a:lnRef idx="2"><a:scrgbClr r="0" g="0" b="0"/></a:lnRef><a:fillRef idx="1"><a:scrgbClr r="0" g="0" b="0"/></a:fillRef>'
                 '<a:effectRef idx="0"><a:scrgbClr r="0" g="0" b="0"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></dsp:style>')
        body = ('<a:bodyPr spcFirstLastPara="0" vert="horz" wrap="square" lIns="64008" tIns="64008" rIns="64008" bIns="64008" numCol="1" spcCol="1270" anchor="ctr" anchorCtr="0"><a:noAutofit/></a:bodyPr>'
                '<a:lstStyle/><a:p><a:pPr marL="0" lvl="0" indent="0" algn="ctr" defTabSz="755650"><a:lnSpc><a:spcPct val="90000"/></a:lnSpc><a:spcBef><a:spcPct val="0"/></a:spcBef>'
                f'<a:spcAft><a:spcPct val="35000"/></a:spcAft><a:buNone/></a:pPr><a:r><a:rPr lang="en-US" sz="1700" kern="1200"/><a:t>{text}</a:t></a:r></a:p>{extra_paras}')
        txxfrm = f'<dsp:txXfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></dsp:txXfrm>'
    else:
        fill = '<a:solidFill><a:srgbClr val="4472C4"/></a:solidFill>'
        style = ""
        rpr = run_props if run_props.startswith("<") else (f"<a:rPr{run_props}/>" if run_props else "")
        body = f'<a:bodyPr anchor="ctr"/><a:lstStyle/><a:p><a:pPr algn="ctr"/><a:r>{rpr}<a:t>{text}</a:t></a:r></a:p>{extra_paras}'
        txxfrm = ""
    return (
        f'<dsp:sp modelId="{{2000000{i}-0000-0000-0000-000000000000}}"><dsp:nvSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvSpPr/></dsp:nvSpPr>'
        f'<dsp:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="{preset}"><a:avLst/></a:prstGeom>{fill}</dsp:spPr>'
        f'{style}<dsp:txBody>{body}</dsp:txBody>{txxfrm}</dsp:sp>'
    )


def smartart_shapes(layout, office, run_props="", extra_paras=""):
    if layout == "list":
        return "".join(dsp_shape(i, 200000 + (i - 1) * 2600000, 600000, 2400000, 1440000, "rect", f"Item {i}", office, run_props, extra_paras) for i in range(1, 4))
    if layout == "process":
        out = ""
        for i in range(1, 4):
            out += dsp_shape(i, 100000 + (i - 1) * 2900000, 600000, 2200000, 1320000, "roundRect", f"Step {i}", office, run_props, extra_paras)
            if i < 3:
                out += dsp_shape(i + 5, 2400000 + (i - 1) * 2900000, 1050000, 450000, 420000, "rightArrow", "", office)
        return out.replace("<a:t></a:t>", "<a:t> </a:t>")
    if layout == "cycle":
        out = "".join(dsp_shape(i, 2600000 + int(1500000 * [0, 1, -1][i - 1]), 200000 + [0, 1600000, 1600000][i - 1], 1300000, 1300000, "ellipse", f"Phase {i}", office) for i in range(1, 4))
        out += dsp_shape(7, 2000000, 300000, 3800000, 3200000, "circularArrow", " ", office)
        return out
    if layout == "hierarchy":
        out = dsp_shape(1, 3100000, 100000, 2200000, 1000000, "rect", "Lead", office)
        out += dsp_shape(2, 700000, 1700000, 2200000, 1000000, "rect", "Team A", office)
        out += dsp_shape(3, 5500000, 1700000, 2200000, 1000000, "rect", "Team B", office)
        out += ('<dsp:sp modelId="{30000001-0000-0000-0000-000000000000}"><dsp:nvSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvSpPr/></dsp:nvSpPr>'
                '<dsp:spPr><a:xfrm><a:off x="1800000" y="1100000"/><a:ext cx="4800000" cy="600000"/></a:xfrm><a:custGeom><a:avLst/><a:gdLst/><a:ahLst/><a:cxnLst/><a:rect l="0" t="0" r="0" b="0"/>'
                '<a:pathLst><a:path><a:moveTo><a:pt x="2400000" y="0"/></a:moveTo><a:lnTo><a:pt x="2400000" y="300000"/></a:lnTo><a:lnTo><a:pt x="0" y="300000"/></a:lnTo><a:lnTo><a:pt x="0" y="600000"/></a:lnTo></a:path></a:pathLst></a:custGeom>'
                '<a:noFill/><a:ln w="12700"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill></a:ln></dsp:spPr><dsp:txBody><a:bodyPr/><a:lstStyle/><a:p><a:endParaRPr lang="en-US"/></a:p></dsp:txBody></dsp:sp>')
        return out
    raise ValueError(layout)


def smartart_file(fmt, layout="list", office=False, where="data", with_drawing=True, run_props="", extra_paras="", bare=False):
    shapes = smartart_shapes(layout, office, run_props, extra_paras)
    if bare:
        shapes = shapes.replace('<a:bodyPr anchor="ctr"/>', "<a:bodyPr/>").replace('<a:pPr algn="ctr"/>', "")
    data_rel = where == "data"
    host_rel = where == "host"
    rid = "rId9" if host_rel else "rIdDrawing"
    if fmt == "pptx":
        parts, overrides = dgm_parts("ppt", shapes, host_rel, data_rel, with_drawing, rid)
        frame = ('<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="Diagram 3"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>'
                 '<p:xfrm><a:off x="1524000" y="1397000"/><a:ext cx="8128000" cy="4064000"/></p:xfrm><a:graphic>'
                 f'<a:graphicData uri="{DGM}"><dgm:relIds xmlns:dgm="{DGM}" r:dm="rId2" r:lo="rId3" r:qs="rId4" r:cs="rId5"/></a:graphicData></a:graphic></p:graphicFrame>')
        rels = [("rId2", "dgmData", "../diagrams/data1.xml"), ("rId3", "dgmLayout", "../diagrams/layout1.xml"),
                ("rId4", "dgmStyle", "../diagrams/quickStyle1.xml"), ("rId5", "dgmColors", "../diagrams/colors1.xml")]
        if with_drawing and host_rel:
            rels.append((rid, "dgmDrawing", "../diagrams/drawing1.xml"))
        return pptx(frame, slide_rels=rels, extra_parts=parts, extra_overrides=overrides)
    if fmt == "docx":
        parts, overrides = dgm_parts("word", shapes, host_rel, data_rel, with_drawing, rid)
        cx, cy = 5486400, 3200400
        graphic = (f'<a:graphic><a:graphicData uri="{DGM}"><dgm:relIds r:dm="rId2" r:lo="rId3" r:qs="rId4" r:cs="rId5"/></a:graphicData></a:graphic>')
        rels = [("rId2", "dgmData", "diagrams/data1.xml"), ("rId3", "dgmLayout", "diagrams/layout1.xml"),
                ("rId4", "dgmStyle", "diagrams/quickStyle1.xml"), ("rId5", "dgmColors", "diagrams/colors1.xml")]
        if with_drawing and host_rel:
            rels.append((rid, "dgmDrawing", "diagrams/drawing1.xml"))
        return docx(para("SmartArt:") + docx_inline(graphic, cx, cy, 1, "Diagram"), doc_rels=rels, extra_parts=parts, extra_overrides=overrides)
    if fmt == "xlsx":
        parts, overrides = dgm_parts("xl", shapes, host_rel, data_rel, with_drawing, rid)
        frame = ('<xdr:graphicFrame macro=""><xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Diagram 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr>'
                 '<xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm><a:graphic>'
                 f'<a:graphicData uri="{DGM}"><dgm:relIds r:dm="rId2" r:lo="rId3" r:qs="rId4" r:cs="rId5"/></a:graphicData></a:graphic></xdr:graphicFrame>')
        rels = [("rId2", "dgmData", "../diagrams/data1.xml"), ("rId3", "dgmLayout", "../diagrams/layout1.xml"),
                ("rId4", "dgmStyle", "../diagrams/quickStyle1.xml"), ("rId5", "dgmColors", "../diagrams/colors1.xml")]
        return xlsx_with_drawing(frame, rels, extra_parts=parts, extra_overrides=overrides)
    raise ValueError(fmt)


def make_smartart():
    second = '<a:p><a:pPr algn="ctr"/><a:r><a:t>second line</a:t></a:r></a:p>'
    probes = [
        ("sa-pptx-list-minimal-datarel", "pptx", dict(layout="list"), "Block list, minimal saved drawing, drawing link in the data part's relationships (what today's tests build)"),
        ("sa-pptx-list-minimal-hostrel", "pptx", dict(layout="list", where="host"), "Same, but the drawing link sits in the slide's relationships, where I understand Office puts it (to confirm with a real Office file)"),
        ("sa-pptx-list-office-datarel", "pptx", dict(layout="list", office=True), "Block list, saved drawing written the way Office writes it (theme style refs, line join, empty effect list, sized text, text box), data-part link"),
        ("sa-pptx-list-office-hostrel", "pptx", dict(layout="list", office=True, where="host"), "Office-style saved drawing with the link in the slide's relationships (closest to a real Office file)"),
        ("sa-pptx-process-minimal", "pptx", dict(layout="process"), "Basic process: rounded boxes and right arrows, minimal styling"),
        ("sa-pptx-cycle-minimal", "pptx", dict(layout="cycle"), "Basic cycle: circles and a circular arrow"),
        ("sa-pptx-hierarchy-minimal", "pptx", dict(layout="hierarchy"), "Org chart: boxes joined by connector paths (custGeom)"),
        ("sa-pptx-no-drawing", "pptx", dict(layout="list", with_drawing=False), "SmartArt without a saved drawing (as non-Office tools write it)"),
        ("sa-docx-list-minimal-datarel", "docx", dict(layout="list"), "Word block list, minimal saved drawing, data-part link"),
        ("sa-docx-list-bare", "docx", dict(layout="list", bare=True), "Word block list with bare text: no centring, no text anchor, no run formatting"),
        ("sa-docx-list-minimal-hostrel", "docx", dict(layout="list", where="host"), "Word block list, minimal, link in the document's relationships"),
        ("sa-docx-list-office-hostrel", "docx", dict(layout="list", office=True, where="host"), "Word block list written the way Office writes it"),
        ("sa-docx-list-bold", "docx", dict(layout="list", run_props=' b="1"'), "Word SmartArt with bold text"),
        ("sa-docx-list-sized", "docx", dict(layout="list", run_props=' sz="2000"'), "Word SmartArt with a text size"),
        ("sa-docx-list-lang", "docx", dict(layout="list", run_props=' lang="en-US"'), "Word SmartArt whose runs carry lang only (Office always writes it)"),
        ("sa-docx-list-coloured", "docx", dict(layout="list", run_props='<a:rPr><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill></a:rPr>'), "Word SmartArt with white text"),
        ("sa-docx-list-two-lines", "docx", dict(layout="list", extra_paras=second), "Word SmartArt with two paragraphs in a box"),
        ("sa-docx-process-minimal", "docx", dict(layout="process"), "Word basic process with arrows"),
        ("sa-docx-no-drawing", "docx", dict(layout="list", with_drawing=False), "Word SmartArt without a saved drawing"),
        ("sa-xlsx-list-minimal", "xlsx", dict(layout="list"), "Excel sheet with SmartArt (assumed out of scope)"),
    ]
    for pid, fmt, kw, text in probes:
        save("smartart", pid, fmt, smartart_file(fmt, **kw), text)


# ---------------------------------------------------------------- controls

def make_controls():
    save("controls", "ctl-pptx-rect", "pptx", pptx(sp("rect", "Control")), "Control: one plain rectangle with text (must convert)", "converts")
    save("controls", "ctl-docx-text", "docx", docx(para("Control paragraph.") + para(LOREM)), "Control: two plain paragraphs (must convert)", "converts")
    save("controls", "ctl-xlsx-cells", "xlsx", xlsx(), "Control: a small table of cells (must convert)", "converts")


if __name__ == "__main__":
    make_controls()
    make_images()
    make_shapes()
    make_charts()
    make_smartart()
    with open(os.path.join(OUT, "manifest.json"), "w") as fh:
        json.dump(MANIFEST, fh, indent=1)
    print(f"wrote {len(MANIFEST)} files to {OUT}")
