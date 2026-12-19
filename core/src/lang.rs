//! The Quill language. Parameters are bound as values and are never re-parsed.
use crate::{Error, Value, MAX_COMMAND, MAX_PARAMS, MAX_TEXT};

const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Int,
    Text,
    Bool,
    Real,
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
    /// The columns of a table: name, type, indexed, unique.
    Columns(String),
    Indexes(String),
    Tidy,
    Make(String, Vec<(String, Kind)>),
    Scrap(String),
    /// Table, columns, unique.
    Index(String, Vec<String>, bool),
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
    Real(f64),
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
            let mut fraction = false;
            if chars.peek() == Some(&'.') {
                let mut ahead = chars.clone();
                ahead.next();
                if ahead.peek().is_some_and(char::is_ascii_digit) {
                    fraction = true;
                    num.push('.');
                    chars.next();
                    while let Some(&n) = chars.peek() {
                        if !n.is_ascii_digit() {
                            break;
                        }
                        num.push(n);
                        chars.next();
                    }
                }
            }
            if fraction {
                let n: f64 = num.parse().map_err(|_| Error::new("invalid number"))?;
                if !n.is_finite() {
                    return Err(Error::new("invalid number"));
                }
                out.push(Token::Real(n));
            } else {
                let n = num.parse().map_err(|_| Error::new("invalid number"))?;
                out.push(Token::Int(n));
            }
        } else if c == '"' || c == '\'' {
            let quote = c;
            let mut text = String::new();
            loop {
                match chars.next() {
                    // Two quotes in a row stand for one, as in SQLite.
                    Some(q) if q == quote && quote == '\'' && chars.peek() == Some(&'\'') => {
                        chars.next();
                        text.push('\'');
                    }
                    Some(q) if q == quote => break,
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
                ('<', false) if chars.peek() == Some(&'>') => {
                    chars.next();
                    "!="
                }
                ('<', false) => "<",
                ('*', _) => "*",
                (';', _) => ";",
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
    while out.last() == Some(&Token::Sym(";")) {
        out.pop();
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
            Some(Token::Real(n)) => Value::Real(*n),
            Some(Token::Text(s)) => Value::Text(s.clone()),
            Some(Token::Word(w)) if w == "yes" || w == "true" => Value::Bool(true),
            Some(Token::Word(w)) if w == "no" || w == "false" => Value::Bool(false),
            Some(Token::Word(w)) if w == "nothing" || w == "null" => Value::Nothing,
            Some(Token::Sym("?")) => {
                let v = self.params.get(self.used).cloned();
                self.used += 1;
                v.ok_or_else(|| Error::new("not enough parameters"))?
            }
            _ => return Err(Error::new("expected a value")),
        };
        match &value {
            Value::Text(s) if s.len() > MAX_TEXT => Err(Error::new("text is too long")),
            Value::Real(n) if !n.is_finite() => Err(Error::new("numbers must be finite")),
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
        if self.eat_word("is") {
            let negate = self.eat_word("not");
            if !self.eat_word("null") && !self.eat_word("nothing") {
                return Err(Error::new("expected null"));
            }
            let found = Expr::Cmp(column, Cmp::Eq, Value::Nothing);
            return Ok(if negate { Expr::Not(Box::new(found)) } else { found });
        }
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
        if self.eat_word("everything") || self.every_row() {
            Ok(None)
        } else if self.eat_word("when") || self.eat_word("where") {
            self.any(0).map(Some)
        } else {
            Err(Error::new(
                "add 'where <condition>' (or 'where all' to mean every row)",
            ))
        }
    }

    fn kind(&mut self) -> Result<Kind, Error> {
        match self.name()?.as_str() {
            "int" | "integer" => Ok(Kind::Int),
            "text" => Ok(Kind::Text),
            "real" | "float" | "double" => Ok(Kind::Real),
            "bool" | "boolean" => Ok(Kind::Bool),
            _ => Err(Error::new("type must be int, text or bool")),
        }
    }

    /// `where all`, when nothing follows. A column called `all` still works
    /// in a real condition such as `where all = ?`.
    fn every_row(&mut self) -> bool {
        let hit = matches!(self.tokens.get(self.pos), Some(Token::Word(w)) if w == "where")
            && matches!(self.tokens.get(self.pos + 1), Some(Token::Word(w)) if w == "all")
            && self.pos + 2 == self.tokens.len();
        self.pos += 2 * usize::from(hit);
        hit
    }

    fn filter(&mut self) -> Result<Option<Expr>, Error> {
        if self.eat_word("when") || self.eat_word("where") {
            self.any(0).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Column types, using familiar names too.
    fn familiar_command(&mut self, verb: &str) -> Result<Option<Command>, Error> {
        Ok(Some(match verb {
            "create" => {
                if self.eat_word("table") {
                    return Ok(Some(self.make()?));
                }
                let unique = self.eat_word("unique");
                if !self.eat_word("index") {
                    return Err(Error::new("expected 'table' or 'index'"));
                }
                if !self.eat_word("on") {
                    self.name()?; // the index name is not needed
                    if !self.eat_word("on") {
                        return Err(Error::new("expected 'on'"));
                    }
                }
                let table = self.name()?;
                self.expect("(")?;
                let mut columns = vec![self.name()?];
                while self.eat(",") {
                    columns.push(self.name()?);
                }
                self.expect(")")?;
                Command::Index(table, columns, unique)
            }
            "drop" => {
                if !self.eat_word("table") {
                    return Err(Error::new("expected 'table'"));
                }
                Command::Scrap(self.name()?)
            }
            "alter" => {
                if !self.eat_word("table") {
                    return Err(Error::new("expected 'table'"));
                }
                let table = self.name()?;
                if !self.eat_word("add") {
                    return Err(Error::new("expected 'add'"));
                }
                self.eat_word("column");
                Command::Grow(table, self.name()?, self.kind()?)
            }
            "insert" => {
                if !self.eat_word("into") {
                    return Err(Error::new("expected 'into'"));
                }
                let table = self.name()?;
                self.expect("(")?;
                let mut names = Vec::new();
                loop {
                    names.push(self.name()?);
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect(")")?;
                if !self.eat_word("values") {
                    return Err(Error::new("expected 'values'"));
                }
                self.expect("(")?;
                let mut pairs: Vec<(String, Value)> = Vec::new();
                for name in names {
                    if pairs.iter().any(|(n, _)| *n == name) {
                        return Err(Error::new("column given twice"));
                    }
                    if !pairs.is_empty() {
                        self.expect(",")?;
                    }
                    pairs.push((name, self.value()?));
                }
                self.expect(")")?;
                Command::Put(table, pairs)
            }
            "update" => {
                let table = self.name()?;
                if !self.eat_word("set") {
                    return Err(Error::new("expected 'set'"));
                }
                let pairs = self.pairs()?;
                Command::Change(table, pairs, self.target()?)
            }
            "delete" => {
                if !self.eat_word("from") {
                    return Err(Error::new("expected 'from'"));
                }
                let table = self.name()?;
                Command::Remove(table, self.target()?)
            }
            "vacuum" => Command::Tidy,
            "show" => {
                if self.eat_word("columns") {
                    self.eat_word("from");
                    Command::Columns(self.name()?)
                } else if self.eat_word("indexes") {
                    self.eat_word("from");
                    Command::Indexes(self.name()?)
                } else if self.eat_word("tables") {
                    Command::Tables
                } else {
                    return Err(Error::new("expected 'tables', 'columns' or 'indexes'"));
                }
            }
            "select" => return self.select().map(Some),
            _ => return Ok(None),
        }))
    }

    fn select(&mut self) -> Result<Command, Error> {
        let mut show = Vec::new();
        let mut measure: Option<(Option<Measure>, String)> = None;
        if self.eat("*") {
            // every column
        } else {
            loop {
                let name = self.name()?;
                let function = match name.as_str() {
                    "count" | "sum" | "min" | "max" if self.eat("(") => Some(name.clone()),
                    _ => None,
                };
                match function {
                    Some(f) => {
                        let column = if self.eat("*") {
                            String::new()
                        } else {
                            self.name()?
                        };
                        self.expect(")")?;
                        let what = match f.as_str() {
                            "sum" => Some(Measure::Total),
                            "min" => Some(Measure::Lowest),
                            "max" => Some(Measure::Highest),
                            _ => None,
                        };
                        if measure.is_some() || !show.is_empty() {
                            return Err(Error::new("use one count, sum, min or max on its own"));
                        }
                        if what.is_some() == column.is_empty() {
                            return Err(Error::new("count(*) counts rows; sum, min and max take a column"));
                        }
                        measure = Some((what, column));
                    }
                    None => {
                        if measure.is_some() {
                            return Err(Error::new("use one count, sum, min or max on its own"));
                        }
                        show.push(name);
                        if show.len() > crate::MAX_COLUMNS {
                            return Err(Error::new("too many columns"));
                        }
                    }
                }
                if !self.eat(",") {
                    break;
                }
            }
        }
        if !self.eat_word("from") {
            return Err(Error::new("expected 'from'"));
        }
        let table = self.name()?;
        let when = self.filter()?;
        if let Some((what, column)) = measure {
            return Ok(match what {
                None => Command::Count(table, when),
                Some(what) => Command::Measure(table, column, what, when),
            });
        }
        let sort = if self.eat_word("order") {
            if !self.eat_word("by") {
                return Err(Error::new("expected 'by'"));
            }
            let column = self.name()?;
            let down = self.eat_word("desc");
            self.eat_word("asc");
            Some((column, down))
        } else {
            None
        };
        let mut take = None;
        let mut skip = 0;
        if self.eat_word("limit") {
            take = Some(self.count()?);
            if self.eat_word("offset") {
                skip = self.count()?;
            }
        }
        Ok(Command::Find {
            table,
            show,
            when,
            sort,
            skip,
            take,
        })
    }

    fn count(&mut self) -> Result<usize, Error> {
        match self.value()? {
            Value::Int(n) if n >= 0 => Ok(n as usize),
            _ => Err(Error::new("expected a number of 0 or more")),
        }
    }

    fn make(&mut self) -> Result<Command, Error> {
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
        Ok(Command::Make(table, columns))
    }

    fn command(&mut self) -> Result<Command, Error> {
        let verb = self.name()?;
        if let Some(command) = self.familiar_command(&verb)? {
            return Ok(command);
        }
        Ok(match verb.as_str() {
            "tables" => Command::Tables,
            "columns" => Command::Columns(self.name()?),
            "indexes" => Command::Indexes(self.name()?),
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
            "index" | "unique" => {
                let table = self.name()?;
                let mut columns = vec![self.name()?];
                // More columns may follow, with or without commas.
                while matches!(self.tokens.get(self.pos), Some(Token::Word(_))) {
                    columns.push(self.name()?);
                    self.eat(",");
                }
                Command::Index(table, columns, verb == "unique")
            }
            "make" => self.make()?,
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
