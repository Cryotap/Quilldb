//! The Quill language. Parameters are bound as values and are never re-parsed.
use crate::{Error, Value, MAX_COMMAND, MAX_PARAMS, MAX_TEXT};

const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Int,
    Text,
    Bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Has,
}

#[derive(Clone, Copy, Debug)]
pub enum Measure {
    Total,
    Lowest,
    Highest,
}

#[derive(Debug)]
pub enum Expr {
    Cmp(String, Cmp, Value),
    Not(Box<Expr>),
    // Flat lists, so a long chain cannot overflow the stack.
    All(Vec<Expr>),
    Any(Vec<Expr>),
}

#[derive(Debug)]
pub enum Command {
    Count(String, Option<Expr>),
    /// Table, column, what to work out, condition.
    Measure(String, String, Measure, Option<Expr>),
    /// Add a column: table, name, type.
    Grow(String, String, Kind),
    Tables,
    Tidy,
    Make(String, Vec<(String, Kind)>),
    Scrap(String),
    /// Table, column, unique.
    Index(String, String, bool),
    Put(String, Vec<(String, Value)>),
    Find {
        table: String,
        show: Vec<String>,
        when: Option<Expr>,
        sort: Option<(String, bool)>,
        skip: usize,
        take: Option<usize>,
    },
    Change(String, Vec<(String, Value)>, Option<Expr>),
    Remove(String, Option<Expr>),
}

#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    Int(i64),
    Text(String),
    Sym(&'static str),
}

fn lex(src: &str) -> Result<Vec<Token>, Error> {
    let mut out = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut word = c.to_ascii_lowercase().to_string();
            while let Some(&n) = chars.peek() {
                if !(n.is_ascii_alphanumeric() || n == '_') {
                    break;
                }
                word.push(n.to_ascii_lowercase());
                chars.next();
            }
            out.push(Token::Word(word));
        } else if c.is_ascii_digit() || c == '-' {
            let mut num = c.to_string();
            while let Some(&n) = chars.peek() {
                if !n.is_ascii_digit() {
                    break;
                }
                num.push(n);
                chars.next();
            }
            let n = num.parse().map_err(|_| Error::new("invalid number"))?;
            out.push(Token::Int(n));
        } else if c == '"' {
            let mut text = String::new();
            loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(e @ ('"' | '\\')) => text.push(e),
                        Some('n') => text.push('\n'),
                        _ => return Err(Error::new("invalid escape in text")),
                    },
                    Some(other) => text.push(other),
                    None => return Err(Error::new("unterminated text")),
                }
            }
            out.push(Token::Text(text));
        } else {
            let eq = chars.peek() == Some(&'=');
            let sym = match (c, eq) {
                ('!', true) => "!=",
                ('<', true) => "<=",
                ('>', true) => ">=",
                ('<', false) => "<",
                ('>', false) => ">",
                ('=', _) => "=",
                ('(', _) => "(",
                (')', _) => ")",
                (',', _) => ",",
                ('?', _) => "?",
                _ => return Err(Error::new("unexpected character")),
            };
            if sym.len() == 2 {
                chars.next();
            }
            out.push(Token::Sym(sym));
        }
    }
    Ok(out)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    params: &'a [Value],
    used: usize,
    literals: bool,
}

impl Parser<'_> {
    fn next(&mut self) -> Option<&Token> {
        let t = self.tokens.get(self.pos);
        self.pos += 1;
        t
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let hit = matches!(self.tokens.get(self.pos), Some(Token::Word(w)) if w == word);
        self.pos += usize::from(hit);
        hit
    }

    fn eat(&mut self, sym: &str) -> bool {
        let hit = matches!(self.tokens.get(self.pos), Some(Token::Sym(s)) if *s == sym);
        self.pos += usize::from(hit);
        hit
    }

    fn expect(&mut self, sym: &str) -> Result<(), Error> {
        if self.eat(sym) {
            Ok(())
        } else {
            Err(Error::new(format!("expected '{sym}'")))
        }
    }

    fn name(&mut self) -> Result<String, Error> {
        match self.next() {
            Some(Token::Word(w)) if w.len() <= 64 => Ok(w.clone()),
            _ => Err(Error::new("expected a name")),
        }
    }

    fn value(&mut self) -> Result<Value, Error> {
        // Checked first: with literals off, text glued into a command cannot
        // add a condition or a value of its own.
        let placeholder = matches!(self.tokens.get(self.pos), Some(Token::Sym("?")));
        if !self.literals && !placeholder {
            return Err(Error::new("values must be passed as ? parameters"));
        }
        let value = match self.next() {
            Some(Token::Int(n)) => Value::Int(*n),
            Some(Token::Text(s)) => Value::Text(s.clone()),
            Some(Token::Word(w)) if w == "yes" => Value::Bool(true),
            Some(Token::Word(w)) if w == "no" => Value::Bool(false),
            Some(Token::Word(w)) if w == "nothing" => Value::Nothing,
            Some(Token::Sym("?")) => {
                let v = self.params.get(self.used).cloned();
                self.used += 1;
                v.ok_or_else(|| Error::new("not enough parameters"))?
            }
            _ => return Err(Error::new("expected a value")),
        };
        match &value {
            Value::Text(s) if s.len() > MAX_TEXT => Err(Error::new("text is too long")),
            _ => Ok(value),
        }
    }

    fn pairs(&mut self) -> Result<Vec<(String, Value)>, Error> {
        let mut out: Vec<(String, Value)> = Vec::new();
        loop {
            let name = self.name()?;
            self.expect("=")?;
            if out.iter().any(|(n, _)| *n == name) {
                return Err(Error::new("column given twice"));
            }
            out.push((name, self.value()?));
            if !self.eat(",") {
                return Ok(out);
            }
        }
    }

    fn any(&mut self, depth: usize) -> Result<Expr, Error> {
        let mut items = vec![self.all(depth)?];
        while self.eat_word("or") {
            items.push(self.all(depth)?);
        }
        Ok(if items.len() == 1 {
            items.remove(0)
        } else {
            Expr::Any(items)
        })
    }

    fn all(&mut self, depth: usize) -> Result<Expr, Error> {
        let mut items = vec![self.term(depth)?];
        while self.eat_word("and") {
            items.push(self.term(depth)?);
        }
        Ok(if items.len() == 1 {
            items.remove(0)
        } else {
            Expr::All(items)
        })
    }

    fn term(&mut self, depth: usize) -> Result<Expr, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::new("condition is nested too deeply"));
        }
        if self.eat_word("not") {
            return Ok(Expr::Not(Box::new(self.term(depth + 1)?)));
        }
        if self.eat("(") {
            let inner = self.any(depth + 1)?;
            self.expect(")")?;
            return Ok(inner);
        }
        let column = self.name()?;
        let op = match self.next() {
            Some(Token::Sym("=")) => Cmp::Eq,
            Some(Token::Sym("!=")) => Cmp::Ne,
            Some(Token::Sym("<")) => Cmp::Lt,
            Some(Token::Sym("<=")) => Cmp::Le,
            Some(Token::Sym(">")) => Cmp::Gt,
            Some(Token::Sym(">=")) => Cmp::Ge,
            Some(Token::Word(w)) if w == "has" => Cmp::Has,
            _ => return Err(Error::new("expected a comparison")),
        };
        Ok(Expr::Cmp(column, op, self.value()?))
    }

    /// `change` and `remove` must say which rows, so a slip cannot wipe a table.
    fn target(&mut self) -> Result<Option<Expr>, Error> {
        if self.eat_word("everything") {
            Ok(None)
        } else if self.eat_word("when") {
            self.any(0).map(Some)
        } else {
            Err(Error::new("add 'when <condition>' or 'everything'"))
        }
    }

    fn kind(&mut self) -> Result<Kind, Error> {
        match self.name()?.as_str() {
            "int" => Ok(Kind::Int),
            "text" => Ok(Kind::Text),
            "bool" => Ok(Kind::Bool),
            _ => Err(Error::new("type must be int, text or bool")),
        }
    }

    fn filter(&mut self) -> Result<Option<Expr>, Error> {
        if self.eat_word("when") {
            self.any(0).map(Some)
        } else {
            Ok(None)
        }
    }

    fn command(&mut self) -> Result<Command, Error> {
        let verb = self.name()?;
        Ok(match verb.as_str() {
            "tables" => Command::Tables,
            "count" => Command::Count(self.name()?, self.filter()?),
            "total" | "lowest" | "highest" => {
                let what = match verb.as_str() {
                    "total" => Measure::Total,
                    "lowest" => Measure::Lowest,
                    _ => Measure::Highest,
                };
                let (table, column) = (self.name()?, self.name()?);
                Command::Measure(table, column, what, self.filter()?)
            }
            "grow" => Command::Grow(self.name()?, self.name()?, self.kind()?),
            "tidy" => Command::Tidy,
            "scrap" => Command::Scrap(self.name()?),
            "index" => Command::Index(self.name()?, self.name()?, false),
            "unique" => Command::Index(self.name()?, self.name()?, true),
            "make" => {
                let table = self.name()?;
                self.expect("(")?;
                let mut columns = Vec::new();
                loop {
                    let column = self.name()?;
                    let kind = self.kind()?;
                    columns.push((column, kind));
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect(")")?;
                Command::Make(table, columns)
            }
            "put" => Command::Put(self.name()?, self.pairs()?),
            "find" => {
                let table = self.name()?;
                let mut show = Vec::new();
                if self.eat_word("show") {
                    loop {
                        show.push(self.name()?);
                        if show.len() > crate::MAX_COLUMNS {
                            return Err(Error::new("too many columns"));
                        }
                        if !self.eat(",") {
                            break;
                        }
                    }
                }
                let when = if self.eat_word("when") {
                    Some(self.any(0)?)
                } else {
                    None
                };
                let sort = if self.eat_word("sort") {
                    let column = self.name()?;
                    Some((column, self.eat_word("down")))
                } else {
                    None
                };
                let skip = if self.eat_word("skip") {
                    match self.value()? {
                        Value::Int(n) if n >= 0 => n as usize,
                        _ => return Err(Error::new("skip needs a number of 0 or more")),
                    }
                } else {
                    0
                };
                let take = if self.eat_word("take") {
                    match self.value()? {
                        Value::Int(n) if n >= 0 => Some(n as usize),
                        _ => return Err(Error::new("take needs a number of 0 or more")),
                    }
                } else {
                    None
                };
                Command::Find {
                    table,
                    show,
                    when,
                    sort,
                    skip,
                    take,
                }
            }
            "change" => {
                let table = self.name()?;
                if !self.eat_word("to") {
                    return Err(Error::new("expected 'to'"));
                }
                let pairs = self.pairs()?;
                Command::Change(table, pairs, self.target()?)
            }
            "remove" => {
                let table = self.name()?;
                Command::Remove(table, self.target()?)
            }
            _ => return Err(Error::new("unknown command")),
        })
    }
}

/// A command read once, so it can be bound to many sets of parameters.
pub struct Prepared(Vec<Token>);

pub fn prepare(src: &str) -> Result<Prepared, Error> {
    if src.len() > MAX_COMMAND {
        return Err(Error::new("command is too long"));
    }
    Ok(Prepared(lex(src)?))
}

impl Prepared {
    pub fn bind(&self, params: &[Value], literals: bool) -> Result<Command, Error> {
        if params.len() > MAX_PARAMS {
            return Err(Error::new("too many parameters"));
        }
        let mut p = Parser {
            tokens: &self.0,
            pos: 0,
            params,
            used: 0,
            literals,
        };
        let command = p.command()?;
        if p.pos < p.tokens.len() {
            return Err(Error::new("unexpected text after the command"));
        }
        if p.used != params.len() {
            return Err(Error::new("too many parameters"));
        }
        Ok(command)
    }
}
