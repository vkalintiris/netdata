// SPDX-License-Identifier: GPL-3.0-or-later
//! The drawing of a badge. The colors and the template come from <https://github.com/badges/shields>.

use std::fmt::Write;

use nd_text::number::str2l;
use nd_text::units::format_value_and_unit;

const PADDING: f64 = 4.0;
const KERNING: f64 = 0.2;
const FONT_SIZE: f64 = 11.0;
const MAX_TEXT: usize = 200;

/// The widths of the characters from the space to `~` in Verdana 11, made with `measure-text.js` of the project above.
const WIDTHS: [f64; 95] = [
    3.8671874999999996,
    4.3291015625,
    5.048828125,
    9.001953125,
    6.9931640625,
    11.837890625,
    7.992187499999999,
    2.9541015625,
    4.9951171875,
    4.9951171875,
    6.9931640625,
    9.001953125,
    4.00146484375,
    4.9951171875,
    4.00146484375,
    4.9951171875,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    6.9931640625,
    4.9951171875,
    4.9951171875,
    9.001953125,
    9.001953125,
    9.001953125,
    5.99951171875,
    11.0,
    7.51953125,
    7.541015625,
    7.680664062499999,
    8.4755859375,
    6.95556640625,
    6.32177734375,
    8.529296875,
    8.26611328125,
    4.6298828125,
    5.00048828125,
    7.62158203125,
    6.123046875,
    9.2705078125,
    8.228515625,
    8.658203125,
    6.63330078125,
    8.658203125,
    7.6484375,
    7.51953125,
    6.7783203125,
    8.05126953125,
    7.51953125,
    10.87646484375,
    7.53564453125,
    6.767578125,
    7.53564453125,
    4.9951171875,
    4.9951171875,
    4.9951171875,
    9.001953125,
    6.9931640625,
    6.9931640625,
    6.6064453125,
    6.853515625,
    5.73095703125,
    6.853515625,
    6.552734375,
    3.8671874999999996,
    6.853515625,
    6.9609375,
    3.0185546875,
    3.78662109375,
    6.509765625,
    3.0185546875,
    10.69921875,
    6.9609375,
    6.67626953125,
    6.853515625,
    6.853515625,
    4.6943359375,
    5.73095703125,
    4.33447265625,
    6.9609375,
    6.509765625,
    9.001953125,
    6.509765625,
    6.509765625,
    5.779296875,
    6.982421875,
    4.9951171875,
    6.982421875,
    9.001953125,
];

/// The browser knows the real font: it corrects the widths that the server guessed.
const SCRIPT: &str = concat!(
    r#"<script type="text/javascript">"#,
    r#"var bdg_horiz_padding = 4;"#,
    r#"function netdata_bdge_each(list, attr, value){"#,
    r#"Array.prototype.forEach.call(list, function(el){"#,
    r#"el.setAttribute(attr, value);"#,
    r#"});"#,
    r#"};"#,
    r#"var this_svg = document.currentScript.closest("svg");"#,
    r#"var elem_lbl = this_svg.getElementsByClassName("bdge-lbl-lbl");"#,
    r#"var elem_val = this_svg.getElementsByClassName("bdge-lbl-val");"#,
    r#"var lbl_size = elem_lbl[0].getBBox();"#,
    r#"var val_size = elem_val[0].getBBox();"#,
    r#"var width_total = lbl_size.width + bdg_horiz_padding*2;"#,
    r#"this_svg.getElementsByClassName("bdge-rect-lbl")[0].setAttribute("width", width_total);"#,
    r#"netdata_bdge_each(elem_lbl, "x", (lbl_size.width / 2) + bdg_horiz_padding);"#,
    r#"netdata_bdge_each(elem_val, "x", width_total + (val_size.width / 2) + bdg_horiz_padding);"#,
    r#"var val_rect = this_svg.getElementsByClassName("bdge-rect-val")[0];"#,
    r#"val_rect.setAttribute("width", val_size.width + bdg_horiz_padding*2);"#,
    r#"val_rect.setAttribute("x", width_total);"#,
    r#"width_total += val_size.width + bdg_horiz_padding*2;"#,
    r#"var width_update_elems = this_svg.getElementsByClassName("bdge-ttl-width");"#,
    r#"netdata_bdge_each(width_update_elems, "width", width_total);"#,
    r#"this_svg.setAttribute("width", width_total);"#,
    r#"</script>"#,
);

/// How a badge looks. Everything can come from a URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub label_color: Option<String>,
    /// A color, or rules: `green<80|orange<90|red`.
    pub value_color: Option<String>,
    pub label_text_color: Option<String>,
    pub value_text_color: Option<String>,
    /// Decimals. `None` picks them from the value.
    pub precision: Option<usize>,
    /// Percent, from 100.
    pub scale: i32,
    /// Fixed widths of the label and the value, both positive.
    pub widths: Option<(i32, i32)>,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            label_color: None,
            value_color: None,
            label_text_color: None,
            value_text_color: None,
            precision: None,
            scale: 100,
            widths: None,
        }
    }
}

fn text_width(text: &str) -> f64 {
    let width = |c: char| {
        if !c.is_ascii() {
            return FONT_SIZE;
        }
        let width = (c as usize).checked_sub(32).and_then(|i| WIDTHS.get(i));
        width.map_or(0.0, |w| w + KERNING)
    };
    text.chars().map(width).sum::<f64>() - KERNING + 1.0
}

/// For XML. A cut never splits an entity.
fn escape(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let mut plain = [0; 4];
        let piece = match c {
            '\\' => "/",
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' => "&apos;",
            // XML 1.0 has no way to write the others
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => continue,
            c => c.encode_utf8(&mut plain),
        };
        if out.len() + piece.len() > max {
            break;
        }
        out.push_str(piece);
    }
    out
}

fn named_color(name: &str) -> Option<&'static str> {
    Some(match name {
        "brightgreen" => "4c1",
        "green" => "97CA00",
        "yellow" => "dfb317",
        "yellowgreen" => "a4a61d",
        "orange" => "fe7d37",
        "red" => "e05d44",
        "blue" => "007ec6",
        "grey" | "gray" => "555",
        "lightgrey" | "lightgray" => "9f9f9f",
        _ => return None,
    })
}

/// Digits of an HTML color. Only what this returns goes into the drawing, never the text of the user.
fn color<'a>(given: Option<&'a str>, default: &'a str) -> &'a str {
    let Some(given) = given else {
        return default;
    };
    if matches!(given.len(), 3 | 6) && given.bytes().all(|c| c.is_ascii_hexdigit()) {
        return given;
    }
    named_color(given).unwrap_or(default)
}

#[derive(Clone, Copy)]
enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

/// The color that rules such as `green<80|orange<90|red` give to a value: the first that holds, or else the last.
/// C: `calc_colorz()`.
fn color_of_value(rules: &str, value: f64) -> String {
    use Comparison::*;
    let value = Some(value).filter(|v| v.is_finite());
    let mut color = String::new();
    // a rule without an operator is a plain color, which always holds
    for rule in rules.split('|') {
        color.clear();
        let mut comparison = Greater;
        let mut limit: Option<String> = None;
        let mut chars = rule.chars().peekable();
        while let Some(c) = chars.next() {
            comparison = match c {
                '!' => {
                    chars.next_if_eq(&'=');
                    NotEqual
                }
                '=' | ':' => Equal,
                '}' | ')' | '>' if chars.next_if_eq(&'=').is_some() => GreaterEqual,
                '}' | ')' | '>' => Greater,
                '{' | '(' | '<' if chars.next_if_eq(&'=').is_some() => LessEqual,
                '{' | '(' | '<' if chars.next_if(|c| matches!(c, '>' | ')' | '}')).is_some() => {
                    NotEqual
                }
                '{' | '(' | '<' => Less,
                c => {
                    limit.as_mut().unwrap_or(&mut color).push(c);
                    continue;
                }
            };
            limit = Some(String::new());
        }
        let Some(limit) = limit else {
            break;
        };
        let limit = match limit.as_str() {
            "" | "null" => None,
            // only the integer part counts, as always
            text => Some(str2l(text.as_bytes()) as f64),
        };
        let holds = match (value, limit) {
            (None, None) => true,
            (Some(value), Some(limit)) => match comparison {
                Equal => value == limit,
                NotEqual => value != limit,
                Less => value < limit,
                LessEqual => value <= limit,
                Greater => value > limit,
                GreaterEqual => value >= limit,
            },
            _ => false,
        };
        if holds {
            break;
        }
    }
    color
}

/// Draws a badge as SVG. A value that is not finite is unknown.
pub fn render(label: &str, value: f64, units: &str, look: &Look) -> String {
    let value_text = format_value_and_unit(value, units, look.precision);
    let value_text = String::from_utf8_lossy(&value_text);
    let default_color = if value.is_finite() { "4c1" } else { "999" };
    let rules = look.value_color.as_deref().filter(|c| !c.is_empty());
    let value_color = color_of_value(rules.unwrap_or(default_color), value);

    let scale = f64::from(look.scale.max(100)) / 100.0;
    let fixed = look
        .widths
        .filter(|(label, value)| *label > 0 && *value > 0);
    let (label_width, value_width) = match fixed {
        Some((label, value)) => (f64::from(label), f64::from(value)),
        None => (
            text_width(label) + PADDING * 2.0,
            text_width(&value_text) + PADDING * 2.0,
        ),
    };
    let (label_width, value_width) = (label_width * scale, value_width * scale);
    let width = label_width + value_width;
    let height = 20.0 * scale;
    let (corner, font) = (3.0 * scale, FONT_SIZE * scale);
    let shadow_y = (height - 5.8 * scale).ceil();
    let text_y = (height - 5.8 * scale - 1.0).ceil();
    let label_x = label_width / 2.0;
    let value_x = label_width + value_width / 2.0 - 1.0;

    let label = escape(label, MAX_TEXT);
    let value_text = escape(&value_text, MAX_TEXT);
    let label_color = color(look.label_color.as_deref(), "555");
    let value_color = color(Some(&value_color), "555");
    let label_text = color(look.label_text_color.as_deref(), "fff");
    let value_text_color = color(look.value_text_color.as_deref(), "fff");
    let (mut label_clip, mut value_clip) = (String::new(), String::new());
    if fixed.is_some() {
        label_clip = format!(
            r#"<clipPath id="lbl-rect"><rect class="bdge-rect-lbl" width="{label_width:.2}" height="{height:.2}"/></clipPath>"#
        );
        value_clip = format!(
            r#"<clipPath id="val-rect"><rect class="bdge-rect-val" x="{label_width:.2}" width="{value_width:.2}" height="{height:.2}"/></clipPath>"#
        );
    }

    let mut svg = String::with_capacity(4096);
    // writing to a string cannot fail
    let _ = write!(
        svg,
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{width:.2}" height="{height:.2}">"##,
            r##"<linearGradient id="smooth" x2="0" y2="100%"><stop offset="0" stop-color="#bbb" stop-opacity=".1"/>"##,
            r##"<stop offset="1" stop-opacity=".1"/></linearGradient>"##,
            r##"<mask id="round"><rect class="bdge-ttl-width" width="{width:.2}" height="{height:.2}" rx="{corner:.2}" fill="#fff"/></mask>"##,
            r##"<g mask="url(#round)"><rect class="bdge-rect-lbl" width="{label_width:.2}" height="{height:.2}" fill="#{label_color}"/>{label_clip}"##,
            r##"<rect class="bdge-rect-val" x="{label_width:.2}" width="{value_width:.2}" height="{height:.2}" fill="#{value_color}"/>{value_clip}"##,
            r##"<rect class="bdge-ttl-width" width="{width:.2}" height="{height:.2}" fill="url(#smooth)"/></g>"##,
            r##"<g text-anchor="middle" font-family="DejaVu Sans,Verdana,Geneva,sans-serif" font-size="{font:.2}">"##,
            r##"<text class="bdge-lbl-lbl" x="{label_x:.2}" y="{shadow_y:.0}" fill="#010101" fill-opacity=".3" clip-path="url(#lbl-rect)">{label}</text>"##,
            r##"<text class="bdge-lbl-lbl" x="{label_x:.2}" y="{text_y:.0}" fill="#{label_text}" clip-path="url(#lbl-rect)">{label}</text>"##,
            r##"<text class="bdge-lbl-val" x="{value_x:.2}" y="{shadow_y:.0}" fill="#010101" fill-opacity=".3" clip-path="url(#val-rect)">{value_text}</text>"##,
            r##"<text class="bdge-lbl-val" x="{value_x:.2}" y="{text_y:.0}" fill="#{value_text_color}" clip-path="url(#val-rect)">{value_text}</text></g>{script}</svg>"##,
        ),
        width = width,
        height = height,
        corner = corner,
        label_width = label_width,
        value_width = value_width,
        label_color = label_color,
        value_color = value_color,
        label_clip = label_clip,
        value_clip = value_clip,
        font = font,
        label_x = label_x,
        value_x = value_x,
        shadow_y = shadow_y,
        text_y = text_y,
        label = label,
        label_text = label_text,
        value_text = value_text,
        value_text_color = value_text_color,
        script = if fixed.is_some() { "" } else { SCRIPT },
    );
    svg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_pick_the_color() {
        let rules = "green<80|orange<=90|red";
        for (value, color) in [
            (1.0, "green"),
            (80.0, "orange"),
            (90.0, "orange"),
            (91.0, "red"),
        ] {
            assert_eq!(color_of_value(rules, value), color);
        }
        assert_eq!(color_of_value(rules, f64::NAN), "red");
        assert_eq!(color_of_value("grey:null|blue", f64::INFINITY), "grey");
        assert_eq!(color_of_value("grey:null|blue", 0.0), "blue");
        assert_eq!(color_of_value("red!=5|blue", 5.0), "blue");
        assert_eq!(color_of_value("red<>5|blue{5", 5.0), "blue");
        // no rule holds: the color of the last
        assert_eq!(color_of_value("red>5|blue>9", 1.0), "blue");
    }

    #[test]
    fn nothing_of_the_user_gets_out_of_its_place() {
        let evil = "\"/><script>alert('x')</script>&\\";
        let look = Look {
            label_color: Some(evil.into()),
            value_color: Some(evil.into()),
            label_text_color: Some(evil.into()),
            value_text_color: Some("#000".into()),
            widths: Some((50, 50)),
            ..Look::default()
        };
        let svg = render(evil, 1.0, evil, &look);
        assert!(!svg.contains("<script"));
        assert!(svg.contains(
            ">&quot;/&gt;&lt;script&gt;alert(&apos;x&apos;)&lt;/script&gt;&amp;/</text>"
        ));
        assert_eq!(escape("&&", 6), "&amp;");
    }
}
