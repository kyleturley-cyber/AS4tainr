//! The compiler's checks that CRTBNDRPG reports in its listing before it
//! creates a program (ILE RPG Reference; observed on IBM i 7.5 with
//! tools/golden/listings.txt):
//!
//! - RNF7030 (30): a name used in the calculations is not defined;
//! - RNF7503 (30): an expression has such an operand;
//! - RNF7416 (30): EVAL assigns a numeric value to a character target, or
//!   a character value to a numeric one;
//! - RNF7086 (00): RPG blocks the records of a file (the conditions of
//!   the BLOCK keyword's description);
//! - RNF3546 (20): LIKEREC names the data structure itself (a data
//!   structure named as the record format), with what follows from it:
//!   its subfields are not defined (RNF7030, RNF7503), it cannot be the
//!   result of a file operation (RNF7260), and the record format is then
//!   not used (RNF7066, 00) (PUB400 2026-10-28, tools/golden/verify12.txt
//!   n12_rpgp, n12_rpgx, n12_rpgj: `dcl-ds outr likerec(OUTR: *output)`);
//! - RNF5346 (30): EVAL or CLEAR changes a CONST parameter (the name, an
//!   element, a subfield or %SUBST of it), and RNF7542 (30): a
//!   CONST parameter is passed to a parameter the callee can change
//!   (PUB400 2026-11-12);
//! - RNF0362, RNF0364 and RNF0365 (20): %SUBST of a character field
//!   with a constant start of 0 or less, a start past its declared
//!   length, or a length past its end (PUB400 2026-11-12, 2026-11-13);
//! - RNF7016 (20): DSPLY of a character field longer than 52 bytes
//!   (PUB400 2026-10-30, tools/golden/verify26.txt s26_dsply60);
//! - RNF7547 (30): a float field as an operand of MOVE or MOVEL (PUB400
//!   2026-11-12);
//! - RNF2121 (30) and RNF2109 (40): an externally described file whose
//!   record format has the file's name, without RENAME (PUB400
//!   2026-11-05, tools/golden/verify47.txt p47_crtr).
//!
//! The texts are as4tainr's own.

use super::ast::{keyword, BinOp, CalcLine, Expr, FileOp, Line, Source, Stmt};
use super::data::DType;
use super::program::{Program, Sym};

/// A message of the compiler about source line `line` (0: none).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diag {
    pub line: usize,
    pub id: String,
    pub sev: u8,
    pub text: String,
    /// Where on its line the message points (characters from the start
    /// of the source line, and how many): the listing shows it under the
    /// line with a marker letter rather than in the additional
    /// diagnostic messages (RNF3546: PUB400 2026-10-28,
    /// tools/golden/verify13.txt t13_rpge).
    pub at: Option<(usize, usize)>,
}

/// The checks' messages, and the names that are not defined (with the
/// lines that use them), for the cross reference.
#[derive(Debug, Default)]
pub struct Checked {
    pub diags: Vec<Diag>,
    pub undefined: Vec<(String, usize)>,
}

/// Built-in functions whose arguments name files, procedures or fields
/// rather than being values.
const NAME_BIFS: &[&str] = &[
    "%OPEN", "%EOF", "%FOUND", "%EQUAL", "%STATUS", "%ERROR", "%FIELDS", "%PADDR", "%PARMNUM",
    "%TARGET", "%HANDLER", "%XML", "%DATA", "%GEN", "%NULLIND", "%KDS", "%PROC", "%SIZE", "%ELEM",
    "%ADDR", "%LEN", "%DECPOS", "%PASSED", "%OMITTED",
];

/// Special names the calculations may use without defining them.
fn special(name: &str) -> bool {
    name.starts_with('*')
        || matches!(
            name,
            "UDATE" | "UDAY" | "UMONTH" | "UYEAR" | "PAGE" | "PAGE1" | "PAGE2" | "PAGE3"
        )
        || name.starts_with("PAGE")
}

struct Walker<'a> {
    prog: &'a Program,
    proc: Option<&'a super::program::ProcInfo>,
    out: Checked,
    /// Data structures whose LIKEREC names themselves (RNF3546) in the
    /// scope being checked: they have no subfields.
    bad_ds: Vec<String>,
    /// Record formats a file operation with such a data structure named.
    invalid_io: Vec<String>,
}

impl Walker<'_> {
    fn sym(&self, name: &str) -> Option<&Sym> {
        self.proc
            .and_then(|p| p.syms.get(name))
            .or_else(|| self.prog.syms.get(name))
    }

    fn defined(&self, name: &str) -> bool {
        special(name)
            || self.sym(name).is_some()
            || self.prog.procs.contains_key(name)
            || self.prog.protos.contains_key(name)
            || self.prog.imports.iter().any(|i| i == name)
            || self
                .prog
                .files
                .iter()
                .any(|f| f.decl.name == name || f.format == name)
    }

    /// Note the names of an expression that are not defined; true when
    /// there is one.
    fn expr(&mut self, line: usize, e: &Expr) -> bool {
        let mut bad = false;
        match e {
            Expr::Name { parts, .. } | Expr::Path { parts, .. }
                if parts.len() > 1 && self.bad_ds.contains(&parts[0].to_ascii_uppercase()) =>
            {
                self.undefined(line, &parts[1].to_ascii_uppercase());
                bad = true;
            }
            Expr::Name { parts, args } => {
                let name = parts.join(".");
                if !self.defined(&name) && !self.defined(&parts[0]) {
                    self.undefined(line, &name);
                    bad = true;
                }
                for a in args.iter().flatten() {
                    bad |= self.expr(line, a);
                }
                if let (Some(args), [callee]) = (args, parts.as_slice()) {
                    self.const_arguments(line, callee, args);
                }
            }
            Expr::Path { parts, idx, args } => {
                for i in idx.iter().flatten() {
                    bad |= self.expr(line, i);
                }
                for a in args.iter().flatten() {
                    bad |= self.expr(line, a);
                }
                if !self.defined(&parts[0]) && !self.defined(&parts.join(".")) {
                    self.undefined(line, &parts.join("."));
                    bad = true;
                }
            }
            Expr::IndArray(Some(x)) => bad |= self.expr(line, x),
            Expr::Bif(b, args) if !NAME_BIFS.contains(&b.to_ascii_uppercase().as_str()) => {
                for a in args {
                    bad |= self.expr(line, a);
                }
                if b.eq_ignore_ascii_case("SUBST") {
                    self.subst_constants(line, args);
                }
            }
            Expr::Unary(_, x) => bad |= self.expr(line, x),
            Expr::Bin(_, a, b) => {
                bad |= self.expr(line, a);
                bad |= self.expr(line, b);
            }
            _ => {}
        }
        bad
    }

    /// Whether a value is a CONST parameter of the procedure being
    /// checked.
    fn const_param(&self, e: &Expr) -> bool {
        let (Some(p), Expr::Name { parts, args: None }) = (self.proc, e) else {
            return false;
        };
        let [name] = parts.as_slice() else {
            return false;
        };
        p.params
            .iter()
            .any(|x| x.konst && x.name.eq_ignore_ascii_case(name))
    }

    /// Whether an assignment's target changes a CONST parameter of the
    /// procedure being checked: the parameter, an element of it, a
    /// subfield of it (LIKEDS), or %SUBST of one of those (PUB400
    /// 2026-11-13, IBM i 7.5: RNF5346 for `%subst(p:1:1) = 'x'`,
    /// `p.a = 'x'` and `p(1) = 3`).
    fn changes_const(&self, e: &Expr) -> bool {
        let Some(p) = self.proc else {
            return false;
        };
        match e {
            Expr::Name { parts, .. } | Expr::Path { parts, .. } => parts.first().is_some_and(|n| {
                p.params
                    .iter()
                    .any(|x| x.konst && x.name.eq_ignore_ascii_case(n))
            }),
            Expr::Bif(b, args) if b.eq_ignore_ascii_case("SUBST") => {
                args.first().is_some_and(|a| self.changes_const(a))
            }
            _ => false,
        }
    }

    fn const_changed(&mut self, line: usize) {
        self.out.diags.push(Diag {
            line,
            id: "RNF5346".into(),
            sev: 30,
            text: "A CONST parameter cannot be changed.".into(),
            at: None,
        });
    }

    /// A call's arguments: a CONST parameter passed to a parameter that is
    /// neither CONST nor VALUE, which the callee could change, is RNF7542,
    /// severity 30 (PUB400 2026-11-12, IBM i 7.5: `b(p)` with `p` CONST
    /// and `b`'s parameter by reference).
    fn const_arguments(&mut self, line: usize, callee: &str, args: &[Expr]) {
        let up = callee.to_ascii_uppercase();
        let params = match (self.prog.procs.get(&up), self.prog.protos.get(&up)) {
            (Some(p), _) => &p.params,
            (None, Some(p)) => &p.params,
            (None, None) => return,
        };
        let changing = args
            .iter()
            .zip(params.iter())
            .any(|(a, p)| !p.konst && !p.by_value && self.const_param(a));
        if changing {
            self.out.diags.push(Diag {
                line,
                id: "RNF7542".into(),
                sev: 30,
                text: "A CONST parameter is passed to a parameter that can change it.".into(),
                at: None,
            });
        }
    }

    /// %SUBST of a character field with a constant start (and length): a
    /// literal or a named constant. A start of 0 or less is RNF0362; a
    /// start past the field's declared length is RNF0364; a length past
    /// its end is RNF0365; all severity 20 (PUB400, IBM i 7.5: start 11
    /// and 12 of a 10-character field, start 9 with length 5, 2026-11-12;
    /// start 0, a named constant 11, start 11 of a VARCHAR(10),
    /// 2026-11-13).
    fn subst_constants(&mut self, line: usize, args: &[Expr]) {
        let len = match args.first() {
            Some(Expr::Name { parts, args: None }) => match self.sym(&parts.join(".")) {
                Some(Sym::Var(v)) if v.dim == 0 => match v.dtype {
                    DType::Char(n) | DType::Varchar(n) => i128::from(n),
                    _ => return,
                },
                _ => return,
            },
            _ => return,
        };
        let constant = |e: Option<&Expr>| match e {
            Some(Expr::Num(d)) => d.to_i128().ok(),
            Some(Expr::Name { parts, args: None }) => match self.sym(&parts.join(".")) {
                Some(Sym::Const(super::data::Value::Num(d))) => d.to_i128().ok(),
                _ => None,
            },
            _ => None,
        };
        let Some(start) = constant(args.get(1)) else {
            return;
        };
        let diag = if start < 1 {
            Some((
                "RNF0362",
                format!("The %SUBST start {start} is not a position in the string."),
            ))
        } else if start > len {
            Some((
                "RNF0364",
                format!("The %SUBST start {start} is past the end of the string ({len})."),
            ))
        } else {
            match constant(args.get(2)) {
                Some(n) if n >= 0 && start - 1 + n > len => Some((
                    "RNF0365",
                    format!(
                        "The %SUBST length {n} from start {start} goes past the end of the string ({len})."
                    ),
                )),
                _ => None,
            }
        };
        if let Some((id, text)) = diag {
            self.out.diags.push(Diag {
                line,
                id: id.into(),
                sev: 20,
                text,
                at: None,
            });
        }
    }

    fn undefined(&mut self, line: usize, name: &str) {
        if !self
            .out
            .undefined
            .iter()
            .any(|(n, l)| n == name && *l == line)
        {
            self.out.undefined.push((name.to_string(), line));
            self.out.diags.push(Diag {
                line,
                id: "RNF7030".into(),
                sev: 30,
                text: format!("Name or indicator {name} is not defined."),
                at: None,
            });
        }
    }

    /// A value: RNF7503 when it uses a name that is not defined.
    fn value(&mut self, line: usize, e: &Expr) {
        if self.expr(line, e) {
            self.out.diags.push(Diag {
                line,
                id: "RNF7503".into(),
                sev: 30,
                text: "The expression has an operand that is not defined.".into(),
                at: None,
            });
        }
    }

    fn opt(&mut self, line: usize, e: &Option<Expr>) {
        if let Some(e) = e {
            self.value(line, e);
        }
    }

    fn calc(&mut self, c: &CalcLine) {
        let l = c.line;
        match &c.what {
            Line::Stmt(s) => self.stmt(l, s),
            Line::If(e) | Line::ElseIf(e) | Line::Dow(e) | Line::Dou(e) | Line::When(e) => {
                self.value(l, e)
            }
            Line::For {
                var, from, to, by, ..
            } => {
                self.expr(l, var);
                self.value(l, from);
                self.opt(l, to);
                self.opt(l, by);
            }
            Line::ForEach { var, list } => {
                self.expr(l, var);
                self.value(l, list);
            }
            Line::Do {
                start,
                limit,
                index,
            } => {
                self.opt(l, start);
                self.opt(l, limit);
                if let Some(i) = index {
                    self.expr(l, i);
                }
            }
            Line::Return(e) => self.opt(l, e),
            Line::Cab { f1, f2, .. } => {
                self.value(l, f1);
                self.value(l, f2);
            }
            _ => {}
        }
    }

    fn stmt(&mut self, l: usize, s: &Stmt) {
        match s {
            Stmt::Eval { target, value, .. } => {
                // A subfield of a data structure without subfields
                // (RNF3546) as the target: RNF7503 too (verify12
                // n12_rpgp: `outr.ID = id;` RNF7030 and RNF7503).
                if self.expr(l, target) && self.bad_target(target) {
                    self.out.diags.push(Diag {
                        line: l,
                        id: "RNF7503".into(),
                        sev: 30,
                        text: "The expression has an operand that is not defined.".into(),
                        at: None,
                    });
                }
                self.value(l, value);
                // A CONST parameter cannot be changed: RNF5346, severity
                // 30 (ILE RPG Reference, CONST; PUB400 2026-11-12, IBM i
                // 7.5: `p = 7;` in the procedure).
                if self.changes_const(target) {
                    self.const_changed(l);
                }
                if let (Some(t), Some(v)) = (self.class_of(target), self.class_of(value)) {
                    if t != v {
                        self.out.diags.push(Diag {
                            line: l,
                            id: "RNF7416".into(),
                            sev: 30,
                            text: "The types of the target and the value of the EVAL operation do not match.".into(),
                            at: None,
                        });
                    }
                }
            }
            Stmt::CallP(e) => {
                self.value(l, e);
            }
            Stmt::Call { parms, .. } => {
                for p in parms {
                    self.expr(l, &p.target);
                    self.opt(l, &p.value);
                }
            }
            Stmt::File { key, ds, file, .. } => {
                for k in key.iter().flatten() {
                    self.value(l, k);
                }
                // The result data structure is one without subfields
                // (RNF3546): not valid (verify12 n12_rpgp: `write OUTR
                // outr;` RNF7260).
                if ds
                    .as_ref()
                    .is_some_and(|d| self.bad_ds.contains(&d.to_ascii_uppercase()))
                {
                    self.out.diags.push(Diag {
                        line: l,
                        id: "RNF7260".into(),
                        sev: 30,
                        text: "The data structure in the result field cannot be used with this operation.".into(),
                        at: None,
                    });
                    self.invalid_io.push(file.to_ascii_uppercase());
                }
            }
            Stmt::Dsply { message, response } => {
                self.opt(l, message);
                // At most 52 bytes are displayed (ILE RPG Reference,
                // DSPLY): a longer character field is RNF7016, severity
                // 20 (PUB400 2026-10-30, tools/golden/verify26.txt
                // s26_dsply60, s26_dsply53; 52 compiles, s26_dsply52).
                if let Some(Expr::Name { parts, args: None }) = message {
                    if let Some(Sym::Var(v)) = self.sym(&parts.join(".")) {
                        if let DType::Char(n) = v.dtype {
                            if n > 52 {
                                self.out.diags.push(Diag {
                                    line: l,
                                    id: "RNF7016".into(),
                                    sev: 20,
                                    text: format!(
                                        "DSPLY shows at most 52 bytes; this message is {n}."
                                    ),
                                    at: None,
                                });
                            }
                        }
                    }
                }
                if let Some(r) = response {
                    self.expr(l, r);
                }
            }
            // CLEAR of a CONST parameter: RNF5346 (PUB400 2026-11-13, IBM
            // i 7.5: `clear p;`).
            Stmt::Clear(target) if self.changes_const(target) => self.const_changed(l),
            Stmt::Comp { f1, f2, .. } => {
                self.value(l, f1);
                self.value(l, f2);
            }
            // A float field as factor 2 or result of MOVE or MOVEL is
            // RNF7547, severity 30 (PUB400 2026-11-12, IBM i 7.5: a fixed
            // form MOVE of an 8F field into a character field).
            Stmt::Move { from, to, .. } if self.is_float(from) || self.is_float(to) => {
                self.out.diags.push(Diag {
                    line: l,
                    id: "RNF7547".into(),
                    sev: 30,
                    text: "MOVE and MOVEL do not take a float field.".into(),
                    at: None,
                });
            }
            _ => {}
        }
    }

    /// Whether a value is a float field (or an element of a float array).
    fn is_float(&self, e: &Expr) -> bool {
        match e {
            Expr::Name { parts, .. } => matches!(
                self.sym(&parts.join(".")),
                Some(Sym::Var(v)) if matches!(v.dtype, DType::Float(_))
            ),
            _ => false,
        }
    }

    /// Whether an EVAL target is a subfield of a data structure without
    /// subfields (RNF3546).
    fn bad_target(&self, e: &Expr) -> bool {
        matches!(e, Expr::Name { parts, .. } | Expr::Path { parts, .. }
            if parts.len() > 1 && self.bad_ds.contains(&parts[0].to_ascii_uppercase()))
    }

    /// Whether a value is numeric (Some(true)) or character (Some(false)),
    /// when that is certain.
    fn class_of(&self, e: &Expr) -> Option<bool> {
        match e {
            Expr::Num(_) => Some(true),
            Expr::Str(_) => Some(false),
            Expr::Name { parts, args } => {
                let name = parts.join(".");
                match self.sym(&name)? {
                    Sym::Var(v) if args.is_none() || v.dim > 0 => match v.dtype {
                        DType::Char(_) | DType::Varchar(_) => Some(false),
                        DType::Zoned(..)
                        | DType::Packed(..)
                        | DType::Binary(..)
                        | DType::Int(_)
                        | DType::Uns(_)
                        | DType::Float(_) => Some(true),
                        _ => None,
                    },
                    _ => None,
                }
            }
            Expr::Bin(op, a, b) => {
                let (x, y) = (self.class_of(a)?, self.class_of(b)?);
                match op {
                    BinOp::Add if x == y => Some(x),
                    BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow if x && y => Some(true),
                    _ => None,
                }
            }
            Expr::Bif(b, _) => match b.to_ascii_uppercase().as_str() {
                "%CHAR" | "%TRIM" | "%TRIML" | "%TRIMR" | "%SUBST" | "%EDITC" | "%EDITW"
                | "%XLATE" | "%REPLACE" | "%UPPER" | "%LOWER" | "%STR" => Some(false),
                "%DEC" | "%DECH" | "%INT" | "%INTH" | "%UNS" | "%UNSH" | "%SCAN" | "%CHECK"
                | "%CHECKR" | "%LEN" | "%ELEM" | "%SIZE" | "%ABS" | "%REM" | "%DIV" => Some(true),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Run the checks on a program's calculations.
/// `text`: the source as written (where a message points on its line).
pub fn check(src: &Source, prog: &Program, text: &str) -> Checked {
    let mut w = Walker {
        prog,
        proc: None,
        out: Checked::default(),
        bad_ds: Vec::new(),
        invalid_io: Vec::new(),
    };
    let global_bad = self_likerec(&src.defs, text, &mut w.out.diags);
    w.bad_ds = global_bad.clone();
    for c in &src.calcs {
        w.calc(c);
    }
    for p in &src.procs {
        w.proc = prog.procs.get(&p.name.to_ascii_uppercase());
        let local = self_likerec(&p.defs, text, &mut w.out.diags);
        // A local definition of the name hides the global one.
        w.bad_ds = global_bad
            .iter()
            .filter(|g| !p.defs.iter().any(|d| d.name.eq_ignore_ascii_case(g)))
            .cloned()
            .chain(local)
            .collect();
        for c in &p.calcs {
            w.calc(c);
        }
    }
    // A record format whose only file operations were not valid: not
    // used (RNF7066, verify12 n12_rpgp).
    let mut used: Vec<String> = Vec::new();
    let mut note = |calcs: &[CalcLine]| {
        for c in calcs {
            if let Line::Stmt(Stmt::File { file, ds, .. }) = &c.what {
                let bad = ds.as_ref().is_some_and(|d| {
                    d.eq_ignore_ascii_case(file)
                        && w.invalid_io.contains(&file.to_ascii_uppercase())
                });
                if !bad {
                    used.push(file.to_ascii_uppercase());
                }
            }
        }
    };
    note(&src.calcs);
    for p in &src.procs {
        note(&p.calcs);
    }
    for f in &prog.files {
        let fmt = f.format.to_ascii_uppercase();
        if w.invalid_io.contains(&fmt)
            && !used.contains(&fmt)
            && !used.contains(&f.decl.name.to_ascii_uppercase())
        {
            w.out.diags.push(Diag {
                line: f.decl.line,
                id: "RNF7066".into(),
                sev: 0,
                text: format!("Record format {fmt} is not read or written."),
                at: None,
            });
        }
    }
    // An externally described file whose record format has the file's
    // name (an SQL table) and no RENAME: RNF2121 (30) then RNF2109 (40),
    // both pointing at the file's name on its declaration (PUB400
    // 2026-11-05, tools/golden/verify47.txt p47_crtr: `dcl-f GLD47F` over
    // an SQL table; the same file with rename(GLD47O:GLD47OR) compiled).
    for f in &prog.files {
        if f.program_described || f.fref.is_none() || f.decl.device != "DISK" {
            continue;
        }
        let name = f.decl.name.to_ascii_uppercase();
        if f.format.to_ascii_uppercase() != name {
            continue;
        }
        let at = text.lines().nth(f.decl.line.wrapping_sub(1)).and_then(|l| {
            let up = l.to_ascii_uppercase();
            let k = up.find(&name)?;
            Some((up[..k].chars().count(), name.chars().count()))
        });
        w.out.diags.push(Diag {
            line: f.decl.line,
            id: "RNF2121".into(),
            sev: 30,
            text: format!(
                "File {name} has a record format of the same name, {name}: the format needs RENAME."
            ),
            at,
        });
        w.out.diags.push(Diag {
            line: f.decl.line,
            id: "RNF2109".into(),
            sev: 40,
            text: format!("File {name} cannot be used: its record formats are not all usable."),
            at,
        });
    }
    let mut out = w.out;
    out.diags.extend(blocking(src));
    out.diags.sort_by_key(|d| d.line);
    out
}

/// RNF3546 for each data structure among `defs` whose LIKEREC names the
/// data structure itself; their names.
fn self_likerec(defs: &[super::ast::Def], text: &str, diags: &mut Vec<Diag>) -> Vec<String> {
    let mut out = Vec::new();
    for d in defs {
        if d.kind != super::ast::DefKind::Ds {
            continue;
        }
        let Some(k) = keyword(&d.keywords, "LIKEREC") else {
            continue;
        };
        let fmt = k
            .args
            .first()
            .map(|a| a.trim().to_ascii_uppercase())
            .unwrap_or_default();
        if fmt == d.name.to_ascii_uppercase() {
            // The marker is under LIKEREC's argument (t13_rpge: "aaaa"
            // under OUTR).
            let at = text.lines().nth(d.line.wrapping_sub(1)).and_then(|l| {
                let up = l.to_ascii_uppercase();
                let k = up.find("LIKEREC")?;
                let open = k + up[k..].find('(')? + 1;
                let start = open + up[open..].len() - up[open..].trim_start().len();
                Some((up[..start].chars().count(), fmt.chars().count()))
            });
            diags.push(Diag {
                line: d.line,
                id: "RNF3546".into(),
                sev: 20,
                text: format!("LIKEREC({fmt}) does not name a record format here."),
                at,
            });
            out.push(fmt);
        }
    }
    out
}

/// RNF7086 for each file whose records RPG blocks (ILE RPG Reference,
/// BLOCK keyword): a DISK or SEQ file that is output-only, or input-only
/// and read only with READ, without RECNO, COMMIT, SFILE or BLOCK(*NO).
fn blocking(src: &Source) -> Vec<Diag> {
    let mut ops: Vec<(String, FileOp)> = Vec::new();
    let mut note = |calcs: &[CalcLine]| {
        for c in calcs {
            if let Line::Stmt(Stmt::File { op, file, .. }) = &c.what {
                ops.push((file.to_ascii_uppercase(), *op));
            }
        }
    };
    note(&src.calcs);
    for p in &src.procs {
        note(&p.calcs);
    }
    let mut out = Vec::new();
    for f in &src.files {
        if !matches!(f.device.as_str(), "DISK" | "SEQ") {
            continue;
        }
        let kw = |k: &str| keyword(&f.keywords, k).is_some();
        if kw("RECNO") || kw("COMMIT") || kw("SFILE") {
            continue;
        }
        if keyword(&f.keywords, "BLOCK")
            .and_then(|k| k.args.first())
            .is_some_and(|a| a.trim().eq_ignore_ascii_case("*NO"))
        {
            continue;
        }
        let name = f.name.to_ascii_uppercase();
        let formats: Vec<String> = Vec::new();
        let mine = |n: &str| n == name || formats.iter().any(|x| x == n);
        let blocked = match f.usage {
            'O' => true,
            'I' if !f.add => !ops.iter().any(|(n, op)| {
                mine(n)
                    && !matches!(
                        op,
                        FileOp::Read | FileOp::Open | FileOp::Close | FileOp::Feod
                    )
            }),
            _ => false,
        };
        if blocked {
            out.push(Diag {
                line: f.line,
                id: "RNF7086".into(),
                sev: 0,
                text: format!(
                    "RPG blocks the records of file {name}; its INFDS changes only when a block is read or written."
                ),
                at: None,
            });
        }
    }
    out
}
