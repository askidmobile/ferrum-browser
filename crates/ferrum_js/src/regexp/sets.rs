//! ECMAScript UnicodeSets. A class can contain both individual code
//! points and finite strings. Character predicates are evaluated lazily.
//! The strings are combined at compile time and matched longest first.
use super::*;
use std::{collections::BTreeSet, sync::Arc};
const INVALID: &str = "SyntaxError: invalid Unicode set expression";
const TOO_BIG: &str = "SyntaxError: Unicode set expansion exceeds limit";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Union,
    And,
    Minus,
}
#[derive(Debug, Clone)]
pub(super) struct Expression {
    op: Op,
    negative: bool,
    items: Vec<ClassItem>,
    cost: usize,
}
impl Expression {
    pub(super) fn cost(&self) -> usize {
        self.cost
    }
    pub(super) fn test(&self, c: u32, mode: &Mode) -> bool {
        let test = |v: &ClassItem| class_item_matches(v, c, mode);
        let member = match self.op {
            Op::Union => self.items.iter().any(test),
            Op::And => self.items.iter().all(test),
            Op::Minus => test(&self.items[0]) && !self.items[1..].iter().any(test),
        };
        member != self.negative
    }
}
#[derive(Debug)]
struct Operand {
    predicate: ClassItem,
    words: BTreeSet<Vec<char>>,
    may_string: bool,
}
impl Operand {
    fn single(predicate: ClassItem) -> Self {
        Self {
            predicate,
            words: BTreeSet::new(),
            may_string: false,
        }
    }
    fn combine(op: Op, negative: bool, terms: Vec<Self>) -> Result<Self, String> {
        let mut chars = Vec::with_capacity(terms.len());
        let mut words = BTreeSet::new();
        let mut may_string = false;
        let mut cost = 0;
        for (i, mut term) in terms.into_iter().enumerate() {
            cost += if let ClassItem::Expression(e) = &term.predicate {
                e.cost() + 1
            } else {
                1
            };
            chars.push(term.predicate);
            if i == 0 {
                words = term.words;
                may_string = term.may_string;
            } else {
                match op {
                    Op::Union => {
                        words.extend(term.words);
                        may_string |= term.may_string;
                    }
                    Op::And => {
                        if words.len() > term.words.len() {
                            std::mem::swap(&mut words, &mut term.words)
                        }
                        words.retain(|w| term.words.contains(w));
                        may_string &= term.may_string;
                    }
                    Op::Minus => {
                        for word in &term.words {
                            words.remove(word);
                        }
                    }
                }
            }
        }
        if may_string && negative {
            return Err("SyntaxError: negated Unicode set may contain strings".into());
        }
        let predicate = if !negative && chars.len() == 1 {
            chars.pop().unwrap()
        } else {
            ClassItem::Expression(Arc::new(Expression {
                op,
                negative,
                items: chars,
                cost,
            }))
        };
        Ok(Self {
            predicate,
            words,
            may_string,
        })
    }
    fn node(mut self) -> Node {
        let single = Node::CharClass {
            negated: false,
            items: vec![self.predicate],
        };
        if self.words.is_empty() {
            return single;
        }
        let empty = self.words.remove(&Vec::new());
        let mut options = Vec::new();
        if !self.words.is_empty() {
            options.push(Node::Words(self.words.into_iter().collect()))
        }
        options.push(single);
        if empty {
            options.push(Node::Seq(vec![]))
        }
        Node::Alt(options)
    }
}
pub(super) fn canonical(c: char, re: &Mode) -> char {
    if !re.ignore_case {
        return c;
    }
    let mut base = c;
    properties::folded(c, true, |v| {
        base = base.min(v);
        false
    });
    base
}
fn insert(word: Vec<char>, singles: &mut Vec<char>, strings: &mut BTreeSet<Vec<char>>) {
    if word.len() == 1 {
        singles.push(word[0])
    } else {
        strings.insert(word);
    }
}
fn finite(mut singles: Vec<char>, words: BTreeSet<Vec<char>>) -> Operand {
    singles.sort_unstable();
    singles.dedup();
    Operand {
        predicate: ClassItem::Singles(singles.into()),
        may_string: !words.is_empty(),
        words,
    }
}
impl RegexParser<'_> {
    fn emoji(&mut self, name: &str) -> Result<Operand, String> {
        const DATA: &str = include_str!("data/emoji.tsv");
        let mut singles = Vec::new();
        let mut words = BTreeSet::new();
        for row in DATA.lines() {
            let (kind, seq) = row.split_once('\t').unwrap();
            if name != "RGI_Emoji" && name != kind {
                continue;
            }
            self.expansion = self.expansion.checked_sub(seq.len()).ok_or(TOO_BIG)?;
            for s in seq.split('\t') {
                insert(s.chars().collect(), &mut singles, &mut words)
            }
        }
        if singles.is_empty() && words.is_empty() {
            return Err("SyntaxError: unknown Unicode property".into());
        }
        let mut result = finite(singles, words);
        result.may_string = true;
        Ok(result)
    }
    fn property_operand(&mut self, negative: bool) -> Result<Operand, String> {
        let name = self.property_name()?;
        if let Some(p) = properties::Property::parse(&name) {
            return Ok(Operand::single(ClassItem::Property(p, negative)));
        }
        if negative {
            return Err("SyntaxError: invalid negated string property".into());
        }
        self.emoji(&name)
    }
    pub(super) fn string_property(&mut self, negative: bool) -> Result<Node, String> {
        self.property_operand(negative).map(Operand::node)
    }
    fn set_char(&mut self) -> Result<char, String> {
        let c = self.peek().ok_or(INVALID)?;
        if c != '\\'
            && ("()[]{}/-|".contains(c)
                || "&!#$%*+,.:;<=>?@^`~".contains(c) && self.chars.get(self.pos + 1) == Some(&c))
        {
            return Err(INVALID.into());
        }
        if let ClassItem::Char(c) = self.parse_class_atom()? {
            char::from_u32(c).ok_or_else(|| INVALID.into())
        } else {
            Err(INVALID.into())
        }
    }
    fn quoted_strings(&mut self) -> Result<Operand, String> {
        if self.bump() != Some('{') {
            return Err(INVALID.into());
        }
        let mut words = BTreeSet::new();
        let mut singles = Vec::new();
        let mut current = Vec::new();
        loop {
            match self.peek() {
                Some('|' | '}') => {
                    insert(std::mem::take(&mut current), &mut singles, &mut words);
                    if self.bump() == Some('}') {
                        return Ok(finite(singles, words));
                    }
                }
                _ => {
                    let c = self.set_char()?;
                    current.push(canonical(c, &self.mode))
                }
            }
        }
    }
    fn operand(&mut self) -> Result<Operand, String> {
        if self.peek() == Some('[') {
            self.bump();
            return self.set_expression();
        }
        if self.peek() == Some('\\')
            && let Some(&escape) = self.chars.get(self.pos + 1)
        {
            match escape {
                'q' => {
                    self.pos += 2;
                    return self.quoted_strings();
                }
                'p' | 'P' => {
                    self.pos += 2;
                    return self.property_operand(escape == 'P');
                }
                'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                    return self.parse_class_atom().map(Operand::single);
                }
                _ => {}
            }
        }
        self.set_char()
            .map(|c| Operand::single(ClassItem::Char(c as u32)))
    }
    fn doubled(&self, c: char) -> bool {
        self.peek() == Some(c) && self.chars.get(self.pos + 1) == Some(&c)
    }
    fn set_expression(&mut self) -> Result<Operand, String> {
        if self.depth >= 80 || ferrum_platform::stack_is_low() {
            return Err("SyntaxError: Unicode set nesting limit".into());
        }
        self.depth += 1;
        let negative = self.peek() == Some('^');
        if negative {
            self.bump();
        }
        let mut terms = Vec::new();
        let mut op = None;
        while self.peek() != Some(']') {
            let nested = self.peek() == Some('[');
            let mut term = self.operand()?;
            if self.peek() == Some('-') && !self.doubled('-') {
                if nested || op.is_some_and(|o| o != Op::Union) {
                    return Err(INVALID.into());
                }
                let ClassItem::Char(lo) = term.predicate else {
                    return Err(INVALID.into());
                };
                self.bump();
                let hi = self.set_char()? as u32;
                if lo > hi {
                    return Err(INVALID.into());
                }
                term.predicate = ClassItem::Range(lo, hi);
                op = Some(Op::Union);
            }
            terms.push(term);
            if self.peek() == Some(']') {
                break;
            }
            let next = if self.doubled('&') {
                self.pos += 2;
                if self.peek() == Some('&') {
                    return Err(INVALID.into());
                }
                Op::And
            } else if self.doubled('-') {
                self.pos += 2;
                Op::Minus
            } else {
                Op::Union
            };
            if op.is_some_and(|o| o != next) || self.peek() == Some(']') {
                return Err(INVALID.into());
            }
            op = Some(next);
        }
        self.bump();
        self.depth -= 1;
        Operand::combine(op.unwrap_or(Op::Union), negative, terms)
    }
    pub(super) fn set_class(&mut self) -> Result<Node, String> {
        self.set_expression().map(Operand::node)
    }
}
