// SPDX-FileCopyrightText: Copyright (c) 2024-2025 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Display ($display/$write) support for GEM.
// This module reads the messages of a design's GEM_DISPLAY cells from Yosys JSON,
// and formats them at runtime.

use indexmap::IndexMap;
use std::path::{Path, PathBuf};

/// Information about a GEM_DISPLAY cell extracted from Yosys JSON.
///
/// A message whose arguments don't fit in one cell has several, which `gem_formal.v`
/// gives the same `print`.
#[derive(Debug, Clone)]
pub struct DisplayCellInfo {
    pub message: Message,
    /// Which of the message's argument bits this cell's first one is, from the
    /// gem_args_offset attribute.
    pub args_offset: usize,
    /// The `$print` cell that this cell was made from, from the gem_print attribute.
    /// Netlists made before that attribute have one cell per message.
    pub print: Option<String>,
    /// Whether the message has a clock, from the gem_clocked attribute.
    pub clocked: bool,
    /// Where the message is in the source.
    pub src: Option<String>,
}

/// Where the built-in synthesis puts the text of a netlist's messages.
pub fn text_path(netlist: &Path) -> PathBuf {
    netlist.with_extension("display.json")
}

/// Extract display cell information from a Yosys JSON file.
/// Returns a map from cell name to DisplayCellInfo.
pub fn extract_display_info_from_json(
    json_path: &Path,
) -> Result<IndexMap<String, DisplayCellInfo>, String> {
    let content = std::fs::read_to_string(json_path)
        .map_err(|e| format!("Failed to read JSON file: {}", e))?;

    let json: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse JSON: {}", e))?;

    let mut result = IndexMap::new();

    // Navigate to modules
    let modules = json
        .get("modules")
        .and_then(|m| m.as_object())
        .ok_or("No modules in JSON")?;

    for (_module_name, module) in modules {
        let cells = match module.get("cells").and_then(|c| c.as_object()) {
            Some(c) => c,
            None => continue,
        };

        for (cell_name, cell) in cells {
            if cell.get("type").and_then(|t| t.as_str()) != Some("GEM_DISPLAY") {
                continue;
            }
            let Some(attrs) = cell.get("attributes").and_then(|a| a.as_object()) else {
                continue;
            };
            let text = |name: &str| attrs.get(name).and_then(|v| v.as_str());
            // Yosys writes numbers as binary strings.
            let number = |name: &str| usize::from_str_radix(text(name)?, 2).ok();
            let args_offset = number("gem_args_offset").unwrap_or(0);
            let format = text("gem_format_bits")
                .and_then(text_from_bits)
                // From an older gem_formal.v.
                .or_else(|| text("gem_format").map(|format| format.as_bytes().to_vec()))
                .unwrap_or_default();
            let message = Message::parse(&format)
                .and_then(|message| match number("gem_args_width") {
                    Some(width) if width != message.args_width() => {
                        Err(format!("its values don't have {width} bits"))
                    }
                    _ => Ok(message),
                })
                .unwrap_or_else(|e| {
                    let format = String::from_utf8_lossy(&format).into_owned();
                    if args_offset == 0 {
                        clilog::warn!("Can't read the format of a $display, {:?}: {}", format, e);
                    }
                    Message::literal(format)
                });
            result.insert(
                cell_name.clone(),
                DisplayCellInfo {
                    message,
                    args_offset,
                    print: text("gem_print").map(str::to_string),
                    clocked: number("gem_clocked") != Some(0),
                    src: text("src").map(str::to_string),
                },
            );
        }
    }

    Ok(result)
}

/// The text in gem_format_bits: 8 bits for each byte, then a 1.
fn text_from_bits(bits: &str) -> Option<Vec<u8>> {
    let bits = bits.strip_suffix('1')?;
    if bits.len() % 8 != 0 || !bits.bytes().all(|bit| matches!(bit, b'0' | b'1')) {
        return None;
    }
    let byte = |bits: &[u8]| bits.iter().fold(0, |byte, bit| byte << 1 | (bit - b'0'));
    let text: Vec<u8> = bits.as_bytes().chunks(8).map(byte).collect();
    // Verilog's "" is a zero byte.
    Some(if text == [0] { Vec::new() } else { text })
}

/// A key that sorts the messages of one clock edge as the source has them.
///
/// Yosys numbers its cells in source order, within each instance. The number ends the
/// cell's name, after the path that `flatten` adds. (`$print` also has a PRIORITY, but it
/// starts again in each block, so it can't keep the blocks apart.)
pub fn print_order(print: &str) -> (&str, u64) {
    let path = print.rsplit_once(".$").map_or("", |(path, _)| path);
    let number = print.rsplit('$').next().and_then(|n| n.parse().ok());
    (path, number.unwrap_or(0))
}

/// The value of an argument bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bit {
    Zero,
    One,
    X,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Justify {
    Left,
    Right,
    /// Pads between the sign and the digits.
    Numeric,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Integer {
        base: u32,
        upper: bool,
        /// What a number that isn't negative starts with.
        plus: &'static str,
        show_base: bool,
        group: bool,
        signed: bool,
    },
    Text,
    Unicode,
    Time,
    /// `$time` with `%d`. The frontend makes it a number without bits.
    TimeAsNumber,
}

/// A value in a message, such as `{8:>02h-u}`: 8 bits, right-aligned, padded with zeros
/// to 2 characters, in hex and unsigned.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Value {
    bits: usize,
    justify: Justify,
    pad: char,
    min_width: usize,
    kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Literal(Vec<u8>),
    Value(Value),
}

/// A parsed format string of Yosys's `$print` cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    parts: Vec<Part>,
}

impl Message {
    /// A message without values.
    pub fn literal(text: String) -> Self {
        Self {
            parts: vec![Part::Literal(text.into_bytes())],
        }
    }

    /// Parse the syntax that `Fmt::parse_rtlil` in Yosys's `kernel/fmt.cc` reads.
    pub fn parse(format: &[u8]) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut literal = Vec::new();
        let mut rest = format;
        while let Some((&c, after)) = rest.split_first() {
            rest = after;
            if matches!(c, b'{' | b'}') && rest.first() == Some(&c) {
                literal.push(c);
                rest = &rest[1..];
            } else if c == b'{' {
                let end = rest.iter().position(|&c| c == b'}').ok_or("no '}'")?;
                let spec = String::from_utf8_lossy(&rest[..end]);
                let value =
                    Value::parse(&spec).ok_or_else(|| format!("can't read '{{{spec}}}'"))?;
                if !literal.is_empty() {
                    parts.push(Part::Literal(std::mem::take(&mut literal)));
                }
                parts.push(Part::Value(value));
                rest = &rest[end + 1..];
            } else if c == b'}' {
                return Err("unexpected '}'".to_string());
            } else {
                literal.push(c);
            }
        }
        if !literal.is_empty() {
            parts.push(Part::Literal(literal));
        }
        Ok(Self { parts })
    }

    fn values(&self) -> impl Iterator<Item = &Value> {
        self.parts.iter().filter_map(|part| match part {
            Part::Value(value) => Some(value),
            Part::Literal(_) => None,
        })
    }

    /// How many argument bits the message has.
    pub fn args_width(&self) -> usize {
        self.values().map(|value| value.bits).sum()
    }

    /// Whether the message has `$time` as a number, such as with `%d`.
    pub fn has_time_as_number(&self) -> bool {
        self.values().any(|value| value.kind == Kind::TimeAsNumber)
    }

    /// Add the message's text to `out`. `args` has the first value's lowest bit first, and
    /// `time` is what `$time` gives.
    pub fn render(&self, mut args: &[Bit], time: u64, out: &mut Vec<u8>) {
        assert_eq!(args.len(), self.args_width());
        for part in &self.parts {
            match part {
                Part::Literal(text) => out.extend_from_slice(text),
                Part::Value(value) => {
                    let (bits, rest) = args.split_at(value.bits);
                    args = rest;
                    value.render(bits, time, out);
                }
            }
        }
    }
}

impl Kind {
    /// A number, from the options after its base.
    fn integer(base: u32, upper: bool, mut options: &str) -> Option<Self> {
        let mut take = |option: &str| match options.strip_prefix(option) {
            Some(rest) => {
                options = rest;
                true
            }
            None => false,
        };
        let plus = if take("+") {
            "+"
        } else if take(" ") {
            " "
        } else {
            take("-");
            ""
        };
        Some(Self::Integer {
            base,
            upper,
            plus,
            show_base: take("#"),
            group: take("_"),
            signed: match options {
                "s" => true,
                "u" => false,
                _ => return None,
            },
        })
    }
}

impl Value {
    fn parse(spec: &str) -> Option<Self> {
        let (bits, spec) = spec.split_once(':')?;
        let bits = bits.parse().ok()?;
        if spec == "U" {
            return Some(Self {
                bits,
                justify: Justify::Right,
                pad: ' ',
                min_width: 0,
                kind: Kind::Unicode,
            });
        }
        let mut chars = spec.chars();
        let justify = match chars.next()? {
            '>' => Justify::Right,
            '<' => Justify::Left,
            '=' => Justify::Numeric,
            _ => return None,
        };
        let pad = chars.next()?;
        let spec = chars.as_str();
        let digits = spec.bytes().take_while(u8::is_ascii_digit).count();
        let min_width = match &spec[..digits] {
            "" => 0,
            width => width.parse().ok()?,
        };
        let mut min_width = min_width;
        let (letter, options) = spec[digits..].split_at_checked(1)?;
        let kind = match (letter, options) {
            ("c", "") => Kind::Text,
            ("t" | "r", "") => Kind::Time,
            ("b", _) => Kind::integer(2, false, options)?,
            ("o", _) => Kind::integer(8, false, options)?,
            ("d", _) => Kind::integer(10, false, options)?,
            ("h", _) => Kind::integer(16, false, options)?,
            ("H", _) => Kind::integer(16, true, options)?,
            _ => return None,
        };
        let kind = match kind {
            Kind::Integer { .. } if bits == 0 => {
                // `%d` pads to the longest number of the type, which is 64 bits wide.
                if pad == ' ' && min_width == 1 {
                    min_width = 20;
                }
                Kind::TimeAsNumber
            }
            kind => kind,
        };
        Some(Self {
            bits,
            justify,
            pad,
            min_width,
            kind,
        })
    }

    fn render(&self, bits: &[Bit], time: u64, out: &mut Vec<u8>) {
        let mut prefix = String::new();
        let text = match self.kind {
            Kind::Unicode => {
                let c = char::from_u32(number(bits)).unwrap_or(char::REPLACEMENT_CHARACTER);
                c.to_string().into_bytes()
            }
            // The first character is in the highest bits. Yosys skips the empty ones too.
            Kind::Text => bits
                .chunks(8)
                .rev()
                .map(|byte| number(byte) as u8)
                .filter(|&byte| byte != 0)
                .collect(),
            Kind::Time | Kind::TimeAsNumber => time.to_string().into_bytes(),
            Kind::Integer {
                base,
                upper,
                plus,
                show_base,
                group,
                signed,
            } => {
                let negative = signed && !bits.contains(&Bit::X) && bits.last() == Some(&Bit::One);
                prefix.push_str(if negative { "-" } else { plus });
                if show_base {
                    prefix.push_str(match (base, upper) {
                        (2, _) => "0b",
                        (8, _) => "0o",
                        (10, _) => "0d",
                        (_, false) => "0x",
                        (_, true) => "0X",
                    });
                }
                let negated = negative.then(|| negate(bits));
                let bits = negated.as_deref().unwrap_or(bits);
                let mut digits = if base == 10 {
                    decimal_digits(bits)
                } else {
                    power_of_two_digits(bits, base, upper)
                };
                // Lowest digit first, until the end.
                while digits.len() > 1 && digits.last() == Some(&b'0') {
                    digits.pop();
                }
                if group {
                    let size = if base == 10 { 3 } else { 4 };
                    if self.justify == Justify::Numeric && self.pad == '0' {
                        let length = |digits: usize| digits + (digits - 1) / size;
                        while prefix.len() + length(digits.len()) < self.min_width {
                            digits.push(b'0');
                        }
                    }
                    digits = digits.chunks(size).collect::<Vec<_>>().join(&b'_');
                }
                digits.reverse();
                digits
            }
        };

        let missing = self.min_width.saturating_sub(prefix.len() + text.len());
        let padding = self.pad.to_string().repeat(missing);
        let (prefix, padding) = (prefix.as_bytes(), padding.as_bytes());
        out.extend_from_slice(&match self.justify {
            Justify::Left => [prefix, &text, padding].concat(),
            Justify::Right => [padding, prefix, &text].concat(),
            Justify::Numeric => [prefix, padding, &text].concat(),
        });
    }
}

/// The number that up to 32 bits make. X counts as 0.
fn number(bits: &[Bit]) -> u32 {
    bits.iter()
        .rev()
        .fold(0, |n, &bit| n << 1 | (bit == Bit::One) as u32)
}

/// The two's complement of `bits`, none of which is X.
fn negate(bits: &[Bit]) -> Vec<Bit> {
    let lowest = bits.iter().position(|&bit| bit == Bit::One);
    let flip = |(i, &bit)| match (bit, lowest) {
        (bit, Some(lowest)) if i <= lowest => bit,
        (Bit::Zero, Some(_)) => Bit::One,
        _ => Bit::Zero,
    };
    bits.iter().enumerate().map(flip).collect()
}

/// As in Verilog, a digit is `x` if all of its bits are, and `X` if only some are.
fn unknown_digit(bits: &[Bit]) -> Option<u8> {
    let unknown = bits.iter().filter(|&&bit| bit == Bit::X).count();
    match unknown {
        0 => None,
        n if n == bits.len() => Some(b'x'),
        _ => Some(b'X'),
    }
}

fn power_of_two_digits(bits: &[Bit], base: u32, upper: bool) -> Vec<u8> {
    bits.chunks(base.ilog2() as usize)
        .map(|bits| {
            unknown_digit(bits).unwrap_or_else(|| {
                let digit = char::from_digit(number(bits), base).unwrap() as u8;
                if upper {
                    digit.to_ascii_uppercase()
                } else {
                    digit
                }
            })
        })
        .collect()
}

fn decimal_digits(bits: &[Bit]) -> Vec<u8> {
    if let Some(digit) = unknown_digit(bits) {
        return vec![digit];
    }
    let mut digits = vec![0u8];
    for bit in bits.iter().rev() {
        let mut carry = (*bit == Bit::One) as u8;
        for digit in &mut digits {
            let doubled = *digit * 2 + carry;
            *digit = doubled % 10;
            carry = doubled / 10;
        }
        if carry > 0 {
            digits.push(carry);
        }
    }
    digits.iter().map(|digit| digit + b'0').collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(value: u128, width: usize) -> Vec<Bit> {
        (0..width)
            .map(|i| {
                if value >> i & 1 == 1 {
                    Bit::One
                } else {
                    Bit::Zero
                }
            })
            .collect()
    }

    fn show(format: &str, args: &[Bit]) -> String {
        let mut out = Vec::new();
        let message = Message::parse(format.as_bytes()).unwrap();
        message.render(args, 1234, &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn values_follow_each_other() {
        let args = [bits(0x42, 8), bits(0xf5, 8), bits(1 << 95, 96)].concat();
        assert_eq!(
            show("a={8:>02h-u} s={8:> 4d-s} w={96:>024h-u}\n", &args),
            "a=42 s= -11 w=800000000000000000000000\n"
        );
    }

    #[test]
    fn numbers_match_verilog() {
        let n = |spec: &str, value: u128, width: usize| {
            show(&format!("{{{width}:{spec}}}"), &bits(value, width))
        };
        assert_eq!(n("=0d-s", 0x80, 8), "-128");
        assert_eq!(n("=05d-s", 0xf5, 8), "-0011");
        assert_eq!(n("< 5d-u", 0, 8), "0    ");
        assert_eq!(n(">08b-u", 0b101, 8), "00000101");
        assert_eq!(n(">03o-u", 0o145, 8), "145");
        assert_eq!(n(">04H-u", 0xbeef, 16), "BEEF");
        assert_eq!(n("=0h-s", 0xf5, 8), "-b");
        assert_eq!(
            n("=0d-u", u128::MAX, 128),
            "340282366920938463463374607431768211455"
        );
        assert_eq!(n("> 0d+#_u", 1234567, 32), "+0d1_234_567");
        assert_eq!(n("=09h_u", 0x12345, 32), "0001_2345");
    }

    #[test]
    fn unknown_digits() {
        let mut args = bits(0x0f, 8);
        args[4] = Bit::X;
        assert_eq!(show("{8:>02h-u}", &args), "Xf");
        assert_eq!(show("{8:> 3d-u}", &args), "  X");
        assert_eq!(show("{8:>08b-u}", &args), "000x1111");
        assert_eq!(show("{8:=0d-s}", &[Bit::X; 8]), "x");
    }

    #[test]
    fn text_time_and_braces() {
        assert_eq!(show("{16:> 4c}|{{}}\\n", &bits(0x6869, 16)), "  hi|{}\\n");
        assert_eq!(show("{32:U}", &bits(0x20ac, 32)), "€");
        assert_eq!(show("{0:> 6t} {0:=0d-u}", &[]), "  1234 1234");
        assert_eq!(show("{0:> 1d-u}", &[]), "                1234");
        for bad in ["{", "}", "{8}", "{8:>", "{8:> d}", "{8:> q-u}", "{8:> cu}"] {
            assert!(Message::parse(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn text_in_json() {
        assert_eq!(text_from_bits("0110100100101010").as_deref(), None);
        assert_eq!(
            text_from_bits("01101001001010101").as_deref(),
            Some(&b"i*"[..])
        );
        assert_eq!(text_from_bits("111010011").as_deref(), Some(&b"\xe9"[..]));
        assert_eq!(text_from_bits("1").as_deref(), Some(&b""[..]));
        assert_eq!(text_from_bits("000000001").as_deref(), Some(&b""[..]));
    }

    #[test]
    fn prints_sort_by_instance_then_number() {
        let mut prints = [
            "$flatten\\u.$10",
            "$12",
            "$flatten\\u.$9",
            "$display$a.sv:1$2",
        ];
        prints.sort_by_key(|print| print_order(print));
        assert_eq!(
            prints,
            [
                "$display$a.sv:1$2",
                "$12",
                "$flatten\\u.$9",
                "$flatten\\u.$10"
            ]
        );
    }
}
