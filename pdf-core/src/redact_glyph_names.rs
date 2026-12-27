//! Glyph names that font programs and PDF files refer to by number.

/// The standard strings of the Compact Font Format, in the order of their numbers.
const STANDARD_STRINGS: &str = "\
    .notdef space exclam quotedbl numbersign dollar percent ampersand quoteright parenleft \
    parenright asterisk plus comma hyphen period slash zero one two three four five six seven \
    eight nine colon semicolon less equal greater question at A B C D E F G H I J K L M N O P Q \
    R S T U V W X Y Z bracketleft backslash bracketright asciicircum underscore quoteleft a b c \
    d e f g h i j k l m n o p q r s t u v w x y z braceleft bar braceright asciitilde exclamdown \
    cent sterling fraction yen florin section currency quotesingle quotedblleft guillemotleft \
    guilsinglleft guilsinglright fi fl endash dagger daggerdbl periodcentered paragraph bullet \
    quotesinglbase quotedblbase quotedblright guillemotright ellipsis perthousand questiondown \
    grave acute circumflex tilde macron breve dotaccent dieresis ring cedilla hungarumlaut \
    ogonek caron emdash AE ordfeminine Lslash Oslash OE ordmasculine ae dotlessi lslash oslash \
    oe germandbls onesuperior logicalnot mu trademark Eth onehalf plusminus Thorn onequarter \
    divide brokenbar degree thorn threequarters twosuperior registered minus eth multiply \
    threesuperior copyright Aacute Acircumflex Adieresis Agrave Aring Atilde Ccedilla Eacute \
    Ecircumflex Edieresis Egrave Iacute Icircumflex Idieresis Igrave Ntilde Oacute Ocircumflex \
    Odieresis Ograve Otilde Scaron Uacute Ucircumflex Udieresis Ugrave Yacute Ydieresis Zcaron \
    aacute acircumflex adieresis agrave aring atilde ccedilla eacute ecircumflex edieresis \
    egrave iacute icircumflex idieresis igrave ntilde oacute ocircumflex odieresis ograve otilde \
    scaron uacute ucircumflex udieresis ugrave yacute ydieresis zcaron exclamsmall \
    Hungarumlautsmall dollaroldstyle dollarsuperior ampersandsmall Acutesmall parenleftsuperior \
    parenrightsuperior twodotenleader onedotenleader zerooldstyle oneoldstyle twooldstyle \
    threeoldstyle fouroldstyle fiveoldstyle sixoldstyle sevenoldstyle eightoldstyle nineoldstyle \
    commasuperior threequartersemdash periodsuperior questionsmall asuperior bsuperior \
    centsuperior dsuperior esuperior isuperior lsuperior msuperior nsuperior osuperior rsuperior \
    ssuperior tsuperior ff ffi ffl parenleftinferior parenrightinferior Circumflexsmall \
    hyphensuperior Gravesmall Asmall Bsmall Csmall Dsmall Esmall Fsmall Gsmall Hsmall Ismall \
    Jsmall Ksmall Lsmall Msmall Nsmall Osmall Psmall Qsmall Rsmall Ssmall Tsmall Usmall Vsmall \
    Wsmall Xsmall Ysmall Zsmall colonmonetary onefitted rupiah Tildesmall exclamdownsmall \
    centoldstyle Lslashsmall Scaronsmall Zcaronsmall Dieresissmall Brevesmall Caronsmall \
    Dotaccentsmall Macronsmall figuredash hypheninferior Ogoneksmall Ringsmall Cedillasmall \
    questiondownsmall oneeighth threeeighths fiveeighths seveneighths onethird twothirds \
    zerosuperior foursuperior fivesuperior sixsuperior sevensuperior eightsuperior ninesuperior \
    zeroinferior oneinferior twoinferior threeinferior fourinferior fiveinferior sixinferior \
    seveninferior eightinferior nineinferior centinferior dollarinferior periodinferior \
    commainferior Agravesmall Aacutesmall Acircumflexsmall Atildesmall Adieresissmall Aringsmall \
    AEsmall Ccedillasmall Egravesmall Eacutesmall Ecircumflexsmall Edieresissmall Igravesmall \
    Iacutesmall Icircumflexsmall Idieresissmall Ethsmall Ntildesmall Ogravesmall Oacutesmall \
    Ocircumflexsmall Otildesmall Odieresissmall OEsmall Oslashsmall Ugravesmall Uacutesmall \
    Ucircumflexsmall Udieresissmall Yacutesmall Thornsmall Ydieresissmall 001.000 001.001 \
    001.002 001.003 Black Bold Book Light Medium Regular Roman Semibold";

/// `MacRomanEncoding`, codes 128 to 255.
const MAC_ROMAN_HIGH: &str = "\
    Adieresis Aring Ccedilla Eacute Ntilde Odieresis Udieresis aacute agrave acircumflex \
    adieresis atilde aring ccedilla eacute egrave ecircumflex edieresis iacute igrave \
    icircumflex idieresis ntilde oacute ograve ocircumflex odieresis otilde uacute ugrave \
    ucircumflex udieresis dagger degree cent sterling section bullet paragraph germandbls \
    registered copyright trademark acute dieresis notequal AE Oslash infinity plusminus \
    lessequal greaterequal yen mu partialdiff summation product pi integral ordfeminine \
    ordmasculine Omega ae oslash questiondown exclamdown logicalnot radical florin approxequal \
    Delta guillemotleft guillemotright ellipsis space Agrave Atilde Otilde OE oe endash emdash \
    quotedblleft quotedblright quoteleft quoteright divide lozenge ydieresis Ydieresis fraction \
    currency guilsinglleft guilsinglright fi fl daggerdbl periodcentered quotesinglbase \
    quotedblbase perthousand Acircumflex Ecircumflex Aacute Edieresis Egrave Iacute Icircumflex \
    Idieresis Igrave Oacute Ocircumflex apple Ograve Uacute Ucircumflex Ugrave dotlessi \
    circumflex tilde macron breve dotaccent ring cedilla hungarumlaut ogonek caron";

/// `WinAnsiEncoding`, codes 128 to 255.
const WIN_ANSI_HIGH: &str = "\
    Euro bullet quotesinglbase florin quotedblbase ellipsis dagger daggerdbl circumflex \
    perthousand Scaron guilsinglleft OE bullet Zcaron bullet bullet quoteleft quoteright \
    quotedblleft quotedblright bullet endash emdash tilde trademark scaron guilsinglright oe \
    bullet zcaron Ydieresis space exclamdown cent sterling currency yen brokenbar section \
    dieresis copyright ordfeminine guillemotleft logicalnot hyphen registered macron degree \
    plusminus twosuperior threesuperior acute mu paragraph periodcentered cedilla onesuperior \
    ordmasculine guillemotright onequarter onehalf threequarters questiondown Agrave Aacute \
    Acircumflex Atilde Adieresis Aring AE Ccedilla Egrave Eacute Ecircumflex Edieresis Igrave \
    Iacute Icircumflex Idieresis Eth Ntilde Ograve Oacute Ocircumflex Otilde Odieresis multiply \
    Oslash Ugrave Uacute Ucircumflex Udieresis Yacute Thorn germandbls agrave aacute acircumflex \
    atilde adieresis aring ae ccedilla egrave eacute ecircumflex edieresis igrave iacute \
    icircumflex idieresis eth ntilde ograve oacute ocircumflex otilde odieresis divide oslash \
    ugrave uacute ucircumflex udieresis yacute thorn ydieresis";

/// The codes above 126 that `StandardEncoding` uses, in order. Their glyphs are
/// the standard strings from 96 on.
const STANDARD_HIGH_CODES: [u8; 54] = [
    161, 162, 163, 164, 165, 166, 167, 168, 169, 170, 171, 172, 173, 174, 175, 177, 178, 179, 180,
    182, 183, 184, 185, 186, 187, 188, 189, 191, 193, 194, 195, 196, 197, 198, 199, 200, 202, 203,
    205, 206, 207, 208, 225, 227, 232, 233, 234, 235, 241, 245, 248, 249, 250, 251,
];

/// Glyph names of the public glyph list for new fonts, of Cyrillic letters and of
/// the mathematical fonts of TeX, each with the number of its character.
const LISTED_CHARACTERS: &str = "\
    AEacute 1FC Abreve 102 Alpha 391 Alphatonos 386 Amacron 100 Aogonek 104 Aringacute 1FA Beta \
    392 Cacute 106 Ccaron 10C Ccircumflex 108 Cdotaccent 10A Chi 3A7 Dcaron 10E Dcroat 110 Delta \
    2206 Ebreve 114 Ecaron 11A Edotaccent 116 Emacron 112 Eng 14A Eogonek 118 Epsilon 395 \
    Epsilontonos 388 Eta 397 Etatonos 389 Gamma 393 Gbreve 11E Gcaron 1E6 Gcircumflex 11C \
    Gdotaccent 120 Germandbls 1E9E H18533 25CF H18543 25AA H18551 25AB H22073 25A1 Hbar 126 \
    Hcircumflex 124 IJ 132 Ibreve 12C Idotaccent 130 Ifractur 2111 Ifraktur 2111 Imacron 12A \
    Iogonek 12E Iota 399 Iotadieresis 3AA Iotatonos 38A Itilde 128 Jcircumflex 134 Kappa 39A \
    Lacute 139 Lambda 39B Lcaron 13D Ldot 13F Mu 39C Nacute 143 Ncaron 147 Ng 14A Nu 39D Obreve \
    14E Ohorn 1A0 Ohungarumlaut 150 Omacron 14C Omega 2126 Omegatonos 38F Omicron 39F \
    Omicrontonos 38C Oslashacute 1FE Phi 3A6 Pi 3A0 Psi 3A8 Racute 154 Rcaron 158 Rfractur 211C \
    Rfraktur 211C Rho 3A1 SF010000 250C SF020000 2514 SF030000 2510 SF040000 2518 SF050000 253C \
    SF060000 252C SF070000 2534 SF080000 251C SF090000 2524 SF100000 2500 SF110000 2502 SF190000 \
    2561 SF200000 2562 SF210000 2556 SF220000 2555 SF230000 2563 SF240000 2551 SF250000 2557 \
    SF260000 255D SF270000 255C SF280000 255B SF360000 255E SF370000 255F SF380000 255A SF390000 \
    2554 SF400000 2569 SF410000 2566 SF420000 2560 SF430000 2550 SF440000 256C SF450000 2567 \
    SF460000 2568 SF470000 2564 SF480000 2565 SF490000 2559 SF500000 2558 SF510000 2552 SF520000 \
    2553 SF530000 256B SF540000 256A Sacute 15A Scedilla 15E Scircumflex 15C Sigma 3A3 Tau 3A4 \
    Tbar 166 Tcaron 164 Theta 398 Ubreve 16C Uhorn 1AF Uhungarumlaut 170 Umacron 16A Uogonek 172 \
    Upsilon 3A5 Upsilon1 3D2 Upsilondieresis 3AB Upsilontonos 38E Uring 16E Utilde 168 Wacute \
    1E82 Wcircumflex 174 Wdieresis 1E84 Wgrave 1E80 Xi 39E Ycircumflex 176 Ygrave 1EF2 Zacute \
    179 Zdotaccent 17B Zeta 396 abreve 103 acutecomb 301 aeacute 1FD aleph 2135 alpha 3B1 \
    alphatonos 3AC amacron 101 angbracketleft 27E8 angbracketleftBig 27E8 angbracketleftBigg \
    27E8 angbracketleftbig 27E8 angbracketleftbigg 27E8 angbracketright 27E9 angbracketrightBig \
    27E9 angbracketrightBigg 27E9 angbracketrightbig 27E9 angbracketrightbigg 27E9 angle 2220 \
    angleleft 2329 angleright 232A anoteleia 387 aogonek 105 approxequal 2248 aringacute 1FB \
    arrowboth 2194 arrowbothv 2195 arrowbt 2193 arrowdblboth 21D4 arrowdblbothv 21D5 arrowdblbt \
    21D3 arrowdbldown 21D3 arrowdblleft 21D0 arrowdblright 21D2 arrowdbltp 21D1 arrowdblup 21D1 \
    arrowdown 2193 arrowhookleft 21AA arrowhookright 21A9 arrowleft 2190 arrowleftbothalf 21BD \
    arrowlefttophalf 21BC arrownortheast 2197 arrownorthwest 2196 arrowright 2192 \
    arrowrightbothalf 21C1 arrowrighttophalf 21C0 arrowsoutheast 2198 arrowsouthwest 2199 \
    arrowtp 2191 arrowup 2191 arrowupdn 2195 arrowupdnbse 21A8 arrowvertex 23D0 arrowvertexdbl \
    2016 asteriskmath 2217 backslashBig 5C backslashBigg 5C backslashbig 5C backslashbigg 5C \
    bardbl 2225 beta 3B2 block 2588 braceex 23AA bracehtipdownleft 23DE bracehtipdownright 23DE \
    bracehtipupleft 23DF bracehtipupright 23DF braceleftBig 7B braceleftBigg 7B braceleftbig 7B \
    braceleftbigg 7B braceleftbt 23A9 braceleftmid 23A8 bracelefttp 23A7 bracerightBig 7D \
    bracerightBigg 7D bracerightbig 7D bracerightbigg 7D bracerightbt 23AD bracerightmid 23AC \
    bracerighttp 23AB bracketleftBig 5B bracketleftBigg 5B bracketleftbig 5B bracketleftbigg 5B \
    bracketleftbt 23A3 bracketleftex 23A2 bracketlefttp 23A1 bracketrightBig 5D bracketrightBigg \
    5D bracketrightbig 5D bracketrightbigg 5D bracketrightbt 23A6 bracketrightex 23A5 \
    bracketrighttp 23A4 breve 2D8 cacute 107 caron 2C7 carriagereturn 21B5 ccaron 10D \
    ccircumflex 109 cdotaccent 10B ceilingleft 2308 ceilingleftBig 2308 ceilingleftBigg 2308 \
    ceilingleftbig 2308 ceilingleftbigg 2308 ceilingright 2309 ceilingrightBig 2309 \
    ceilingrightBigg 2309 ceilingrightbig 2309 ceilingrightbigg 2309 chi 3C7 circle 25CB \
    circlecopyrt 25EF circledivide 2298 circledot 2299 circledotdisplay 2A00 circledottext 2A00 \
    circleminus 2296 circlemultiply 2297 circlemultiplydisplay 2A02 circlemultiplytext 2A02 \
    circleplus 2295 circleplusdisplay 2A01 circleplustext 2A01 club 2663 colonmonetary 20A1 \
    congruent 2245 contintegraldisplay 222E contintegraltext 222E coproduct 2210 \
    coproductdisplay 2210 coproducttext 2210 dbar 111 dcaron 10F dcroat 111 delta 3B4 diamond \
    2666 diamondmath 22C4 dieresistonos 385 dkshade 2593 dnblock 2584 dong 20AB dotaccent 2D9 \
    dotbelowcomb 323 dotlessj 237 dotmath 22C5 ebreve 115 ecaron 11B edotaccent 117 element 2208 \
    emacron 113 emptyset 2205 eng 14B eogonek 119 epsilon 3B5 epsilon1 3F5 epsilontonos 3AD \
    equivalence 2261 equivasymptotic 224D estimated 212E eta 3B7 etatonos 3AE exclamdbl 203C \
    existential 2203 female 2640 figuredash 2012 filledbox 25A0 filledrect 25AC fiveeighths 215D \
    flat 266D floorleft 230A floorleftBig 230A floorleftBigg 230A floorleftbig 230A \
    floorleftbigg 230A floorright 230B floorrightBig 230B floorrightBigg 230B floorrightbig 230B \
    floorrightbigg 230B follownotdbleqv 2ABA follows 227B followsequal 2AB0 franc 20A3 gamma 3B3 \
    gbreve 11F gcaron 1E7 gcircumflex 11D gdotaccent 121 gradient 2207 gravecomb 300 \
    greaterequal 2265 greatermuch 226B hatwide 302 hatwider 302 hatwidest 302 hbar 127 \
    hcircumflex 125 heart 2665 hookabovecomb 309 house 2302 hungarumlaut 2DD ibreve 12D ij 133 \
    imacron 12B infinity 221E integral 222B integralbt 2321 integraldisplay 222B integraltext \
    222B integraltp 2320 intersection 2229 intersectiondisplay 22C2 intersectionsq 2293 \
    intersectiontext 22C2 invbullet 25D8 invcircle 25D9 invsmileface 263B iogonek 12F iota 3B9 \
    iotadieresis 3CA iotadieresistonos 390 iotatonos 3AF itilde 129 jcircumflex 135 kappa 3BA \
    kgreenlandic 138 lacute 13A lambda 3BB latticetop 22A4 lcaron 13E ldot 140 lessequal 2264 \
    lessmuch 226A lfblock 258C lira 20A4 logicaland 2227 logicalanddisplay 22C0 logicalandtext \
    22C0 logicalor 2228 logicalordisplay 22C1 logicalortext 22C1 longs 17F lozenge 25CA lscript \
    2113 ltshade 2591 male 2642 mapsto 21A6 minusplus 2213 minute 2032 musicalnote 266A \
    musicalnotedbl 266B nabla 2207 nacute 144 napostrophe 149 natural 266E ncaron 148 \
    negationslash 338 ng 14B notelement 2209 notequal 2260 notsubset 2284 nu 3BD obreve 14F \
    ogonek 2DB ohorn 1A1 ohungarumlaut 151 omacron 14D omega 3C9 omega1 3D6 omegatonos 3CE \
    omicron 3BF omicrontonos 3CC onedotenleader 2024 oneeighth 215B onethird 2153 openbullet \
    25E6 orthogonal 221F oslashacute 1FF owner 220B parenleftBig 28 parenleftBigg 28 \
    parenleftbig 28 parenleftbigg 28 parenleftbt 239D parenleftex 239C parenlefttp 239B \
    parenrightBig 29 parenrightBigg 29 parenrightbig 29 parenrightbigg 29 parenrightbt 23A0 \
    parenrightex 239F parenrighttp 239E partialdiff 2202 perpendicular 22A5 perthousandzero 30 \
    peseta 20A7 phi 3C6 phi1 3D5 pi 3C0 pi1 3D6 precedes 227A precedesequal 2AAF prescription \
    211E prime 2032 product 220F productdisplay 220F producttext 220F propersubset 2282 \
    propersuperset 2283 proportional 221D psi 3C8 quotereversed 201B racute 155 radical 221A \
    radicalBig 221A radicalBigg 221A radicalbig 221A radicalbigg 221A radicalbt 23B7 radicaltp \
    250C radicalvertex 23D0 rcaron 159 reflexsubset 2286 reflexsuperset 2287 revlogicalnot 2310 \
    rho 3C1 rho1 3F1 ring 2DA rtblock 2590 sacute 15B scedilla 15F scircumflex 15D second 2033 \
    seveneighths 215E shade 2592 sharp 266F sigma 3C3 sigma1 3C2 similar 223C similarequal 2243 \
    slashBig 2F slashBigg 2F slashbig 2F slashbigg 2F slurabove 2322 slurbelow 2323 smileface \
    263A spade 2660 star 22C6 subsetsqequal 2291 suchthat 220B summation 2211 summationdisplay \
    2211 summationtext 2211 sun 263C supersetsqequal 2292 suppress 337 tau 3C4 tbar 167 tcaron \
    165 therefore 2234 theta 3B8 theta1 3D1 threeeighths 215C tie 2040 tildecomb 303 tildewide \
    303 tildewider 303 tildewidest 303 tonos 384 triagdn 25BC triaglf 25C4 triagrt 25BA triagup \
    25B2 triangle 25B3 triangleinv 25BD triangleleft 25C1 triangleright 25B7 turnstileleft 22A2 \
    turnstileright 22A3 twodotenleader 2025 twothirds 2154 ubreve 16D uhorn 1B0 uhungarumlaut \
    171 umacron 16B underscoredbl 2017 union 222A uniondisplay 22C3 unionmulti 228E \
    unionmultidisplay 2A04 unionmultitext 2A04 unionsq 2294 unionsqdisplay 2A06 unionsqtext 2A06 \
    uniontext 22C3 universal 2200 uogonek 173 upblock 2580 upsilon 3C5 upsilondieresis 3CB \
    upsilondieresistonos 3B0 upsilontonos 3CD uring 16F utilde 169 vector 20D7 vextenddouble \
    2016 vextendsingle 23D0 visiblespace 2423 wacute 1E83 wcircumflex 175 wdieresis 1E85 \
    weierstrass 2118 wgrave 1E81 wreathproduct 2240 xi 3BE ycircumflex 177 ygrave 1EF3 zacute \
    17A zdotaccent 17C zeta 3B6";

/// The character of a glyph name that is not in one of the Latin encodings.
pub(crate) fn listed_character(name: &str) -> Option<char> {
    let mut words = LISTED_CHARACTERS.split_ascii_whitespace();
    while let (Some(listed), Some(number)) = (words.next(), words.next()) {
        if listed == name {
            return char::from_u32(u32::from_str_radix(number, 16).ok()?);
        }
    }
    None
}

/// How many standard strings there are. Fonts number their own from here on.
pub(crate) const STANDARD_STRING_COUNT: u16 = 391;

pub(crate) fn standard_string(number: u16) -> Option<&'static str> {
    STANDARD_STRINGS
        .split_ascii_whitespace()
        .nth(usize::from(number))
}

/// The number of the standard string that names the glyph of a code in
/// `StandardEncoding`.
pub(crate) fn standard_code_string(code: u8) -> Option<u16> {
    match code {
        32..=126 => Some(u16::from(code) - 31),
        _ => (96..)
            .zip(STANDARD_HIGH_CODES)
            .find_map(|(number, high)| (high == code).then_some(number)),
    }
}

/// The glyph name of a code in one of the encodings that PDF names.
pub(crate) fn encoding_glyph_name(encoding: &[u8], code: u8) -> Option<&'static str> {
    let high = |names: &'static str| {
        names
            .split_ascii_whitespace()
            .nth(usize::from(code).checked_sub(128)?)
    };
    match (encoding, code) {
        (b"StandardEncoding", _) => standard_string(standard_code_string(code)?),
        (b"MacRomanEncoding" | b"WinAnsiEncoding", 39) => Some("quotesingle"),
        (b"MacRomanEncoding" | b"WinAnsiEncoding", 96) => Some("grave"),
        (b"MacRomanEncoding" | b"WinAnsiEncoding", 32..=126) => {
            standard_string(standard_code_string(code)?)
        }
        (b"MacRomanEncoding", _) => high(MAC_ROMAN_HIGH),
        (b"WinAnsiEncoding", _) => high(WIN_ANSI_HIGH),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings_name_the_right_glyphs() {
        let strings = STANDARD_STRINGS.split_ascii_whitespace().count();
        assert_eq!(strings, usize::from(STANDARD_STRING_COUNT));
        for names in [MAC_ROMAN_HIGH, WIN_ANSI_HIGH] {
            assert_eq!(names.split_ascii_whitespace().count(), 128);
        }
        for (encoding, code, name) in [
            ("StandardEncoding", 39, "quoteright"),
            ("StandardEncoding", 126, "asciitilde"),
            ("StandardEncoding", 161, "exclamdown"),
            ("StandardEncoding", 251, "germandbls"),
            ("WinAnsiEncoding", 39, "quotesingle"),
            ("WinAnsiEncoding", 0x80, "Euro"),
            ("WinAnsiEncoding", 0xFF, "ydieresis"),
            ("MacRomanEncoding", 0x8A, "adieresis"),
            ("MacRomanEncoding", 0xFF, "caron"),
        ] {
            let found = encoding_glyph_name(encoding.as_bytes(), code);
            assert_eq!(found, Some(name), "{encoding} {code}");
        }
        assert_eq!(listed_character("alpha"), Some('\u{3B1}'));
        assert_eq!(listed_character("arrowhookleft"), Some('\u{21AA}'));
        assert_eq!(listed_character("arrowhookright"), Some('\u{21A9}'));
        assert_eq!(listed_character("3B1"), None);
        let mut words = LISTED_CHARACTERS.split_ascii_whitespace();
        while let Some(name) = words.next() {
            assert!(words.next().is_some() && listed_character(name).is_some());
        }
        assert_eq!(encoding_glyph_name(b"StandardEncoding", 160), None);
        assert_eq!(encoding_glyph_name(b"WinAnsiEncoding", 127), None);
    }
}
