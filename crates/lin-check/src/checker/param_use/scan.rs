//! The syntactic scan of one parameter's uses in a function body.

use super::signature::Accepts;
use lin_parse::ast::{ArrayElement, Expr, MatchPattern, ObjectField, Param, Pattern, Stmt};
use lin_parse::return_check::for_each_child;
use std::collections::HashSet;

/// One call that receives the parameter: the callee, the argument position, and for every argument
/// whether it is the parameter itself or one of its elements.
pub(super) struct CallUse {
    pub(super) callee: String,
    pub(super) pos: usize,
    pub(super) own: Vec<bool>,
}

pub(super) struct Uses {
    aliases: HashSet<String>,
    elems: HashSet<String>,
    /// The names the body binds itself (locals, parameters, pattern bindings). A call through one of
    /// them is not a call of the module-level function of that name, so it is unknown.
    shadowed: HashSet<String>,
    /// The parameter has to keep its declared type.
    pub(super) declared: bool,
    pub(super) calls: Vec<CallUse>,
}

pub(super) fn pattern_names(p: &Pattern, out: &mut Vec<String>) {
    match p {
        Pattern::Ident(n, _) => out.push(n.clone()),
        Pattern::Object(fields, rest, _) => {
            fields.iter().for_each(|f| pattern_names(&f.pattern, out));
            out.extend(rest.iter().cloned());
        }
        Pattern::Array(elems, rest, _) => {
            elems.iter().for_each(|e| pattern_names(e, out));
            out.extend(rest.iter().cloned());
        }
        Pattern::TypeName(..) | Pattern::Type(..) | Pattern::Literal(_) | Pattern::Wildcard(_) => {}
    }
}

pub(in crate::checker) fn tail(e: &Expr) -> &Expr {
    match e {
        Expr::Block(_, t, ..) => tail(t),
        _ => e,
    }
}
impl Uses {
    /// The uses of the parameter `param` in `body`: the parameter, the locals made from it and the
    /// calls that receive it.
    pub(super) fn scan_param(param: &str, params: &[Param], body: &Expr, resolve: &dyn Fn(&str, usize, &[bool]) -> Accepts) -> Uses {
        let mut shadowed = HashSet::new();
        for p in params {
            let mut names = Vec::new();
            pattern_names(&p.pattern, &mut names);
            shadowed.extend(names);
        }
        bound_names(body, &mut shadowed);
        let mut uses = Uses { aliases: HashSet::from([param.to_string()]), elems: HashSet::new(), shadowed, declared: false, calls: Vec::new() };
        let mut known = 0;
        while known != uses.aliases.len() + uses.elems.len() {
            known = uses.aliases.len() + uses.elems.len();
            uses.scan_bindings(body, resolve);
        }
        uses.scan(body);
        uses
    }

    fn is_alias(&self, e: &Expr) -> bool {
        matches!(e, Expr::Ident(n, _) if self.aliases.contains(n))
    }

    fn is_own(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(n, _) => self.aliases.contains(n) || self.elems.contains(n),
            Expr::Index { object, .. } => self.is_alias(object),
            _ => false,
        }
    }

    /// An array literal that spreads the parameter beside values that are not its own.
    pub(super) fn literal_with_others(&self, e: &Expr) -> bool {
        match tail(e) {
            Expr::Array(elems, ..) => elems.iter().any(|el| match el {
                ArrayElement::Spread(x) => !self.is_alias(x),
                ArrayElement::Expr(x) => !self.is_own(x),
            }),
            _ => false,
        }
    }

    /// The branches of a join hold the parameter beside something else.
    fn mixed(&self, branches: &[&Expr]) -> bool {
        let n = branches.iter().filter(|b| self.is_alias(tail(b))).count();
        n > 0 && n < branches.len()
    }

    fn call(&mut self, callee: Option<&str>, args: &[&Expr]) {
        let own: Vec<bool> = args.iter().map(|a| self.is_own(a)).collect();
        for (pos, a) in args.iter().enumerate() {
            if !self.is_alias(a) {
                self.scan(a);
                continue;
            }
            match callee.filter(|c| !self.shadowed.contains(*c)) {
                Some(c) => self.calls.push(CallUse { callee: c.to_string(), pos, own: own.clone() }),
                None => self.declared = true,
            }
        }
    }

    /// What `value` is in terms of the parameter: the parameter or a container made from it
    /// (`YesAndReturnsIt`), one of its elements, or something else (`Yes`).
    pub(super) fn makes(&self, value: &Expr, resolve: &dyn Fn(&str, usize, &[bool]) -> Accepts) -> Accepts {
        match tail(value) {
            v if self.is_alias(v) => Accepts::YesAndReturnsIt,
            Expr::Ident(n, _) if self.elems.contains(n) => Accepts::YesAndReturnsAnElement,
            Expr::Index { object, .. } if self.is_alias(object) => Accepts::YesAndReturnsAnElement,
            Expr::If { then_branch, else_branch, .. } if self.is_alias(tail(then_branch)) || self.is_alias(tail(else_branch)) => Accepts::YesAndReturnsIt,
            Expr::Match { arms, .. } if arms.iter().any(|a| self.is_alias(tail(&a.body))) => Accepts::YesAndReturnsIt,
            Expr::Array(elems, ..) if elems.iter().any(|el| matches!(el, ArrayElement::Spread(x) if self.is_alias(x))) => Accepts::YesAndReturnsIt,
            call @ (Expr::Call { .. } | Expr::DotCall { .. }) => {
                let (callee, args) = call_parts(call);
                let own: Vec<bool> = args.iter().map(|a| self.is_own(a)).collect();
                let mut made = Accepts::Yes;
                for (pos, a) in args.iter().enumerate() {
                    if self.is_alias(a) {
                        match callee.filter(|c| !self.shadowed.contains(*c)).map(|c| resolve(c, pos, &own)) {
                            Some(Accepts::YesAndReturnsIt) | None | Some(Accepts::No) => made = Accepts::YesAndReturnsIt,
                            Some(Accepts::YesAndReturnsAnElement) if made == Accepts::Yes => made = Accepts::YesAndReturnsAnElement,
                            _ => {}
                        }
                    }
                }
                made
            }
            _ => Accepts::Yes,
        }
    }

    /// The names a `val` binds when its value is, or is made from, the parameter.
    fn bind(&mut self, pattern: &Pattern, value: &Expr, resolve: &dyn Fn(&str, usize, &[bool]) -> Accepts) {
        let mut names = Vec::new();
        pattern_names(pattern, &mut names);
        match self.makes(value, resolve) {
            Accepts::YesAndReturnsIt => {
                if !matches!(pattern, Pattern::Ident(..)) {
                    self.elems.extend(names.iter().cloned());
                }
                self.aliases.extend(names)
            }
            Accepts::YesAndReturnsAnElement => self.elems.extend(names),
            _ => {}
        }
    }

    fn scan(&mut self, e: &Expr) {
        match e {
            Expr::Call { func, args, .. } => {
                let callee = match &**func {
                    Expr::Ident(n, _) => Some(n.as_str()),
                    other => {
                        self.scan(other);
                        None
                    }
                };
                let args: Vec<&Expr> = args.iter().collect();
                self.call(callee, &args);
            }
            Expr::DotCall { receiver, method, args, .. } => {
                let mut all: Vec<&Expr> = vec![receiver];
                all.extend(args.iter().flatten());
                self.call(Some(method.as_str()), &all);
            }
            Expr::IndexAssign { object, key, value, .. } => {
                if self.is_alias(object) {
                    if !self.is_own(value) {
                        self.declared = true;
                    }
                } else {
                    self.scan(object);
                }
                if self.is_alias(value) && !self.is_alias(object) {
                    self.declared = true;
                }
                self.scan(key);
                self.scan(value);
            }
            Expr::Assign { target, value, .. } => {
                if self.is_alias(value) || self.aliases.contains(target) {
                    self.declared = true;
                }
                self.scan(value);
            }
            Expr::Array(elems, ..) => {
                for el in elems {
                    match el {
                        ArrayElement::Expr(x) => {
                            if self.is_alias(x) {
                                self.declared = true;
                            }
                            self.scan(x);
                        }
                        // `[...xs, r]` is a new array whose element type is the join of the two.
                        ArrayElement::Spread(x) => {
                            if !self.is_alias(x) {
                                self.scan(x);
                            }
                        }
                    }
                }
            }
            Expr::Object(fields, ..) => {
                for f in fields {
                    match f {
                        ObjectField::Pair(k, v) => {
                            if self.is_alias(v) {
                                self.declared = true;
                            }
                            self.scan(k);
                            self.scan(v);
                        }
                        ObjectField::Spread(x) => {
                            if self.is_alias(x) {
                                self.declared = true;
                            }
                            self.scan(x);
                        }
                    }
                }
            }
            Expr::If { condition, then_branch, else_branch, .. } => {
                if self.mixed(&[then_branch, else_branch]) {
                    self.declared = true;
                }
                self.scan(condition);
                self.scan(then_branch);
                self.scan(else_branch);
            }
            Expr::Coalesce { left, right, .. } => {
                if self.mixed(&[left, right]) {
                    self.declared = true;
                }
                self.scan(left);
                self.scan(right);
            }
            Expr::Match { scrutinee, arms, .. } => {
                let bodies: Vec<&Expr> = arms.iter().map(|a| &a.body).collect();
                if self.mixed(&bodies) {
                    self.declared = true;
                }
                if self.is_alias(scrutinee) {
                    for arm in arms {
                        if let MatchPattern::Is(p) | MatchPattern::Has(p) = &arm.pattern {
                            let mut names = Vec::new();
                            pattern_names(p, &mut names);
                            self.aliases.extend(names);
                        }
                    }
                }
                self.scan(scrutinee);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.scan(g);
                    }
                    self.scan(&arm.body);
                }
            }
            _ => for_each_child(e, &mut |c| self.scan(c)),
        }
    }

    fn scan_bindings(&mut self, e: &Expr, resolve: &dyn Fn(&str, usize, &[bool]) -> Accepts) {
        if let Expr::Block(stmts, ..) = e {
            for s in stmts {
                match s {
                    Stmt::Val { pattern, value, .. } => self.bind(pattern, value, resolve),
                    Stmt::Var { name, value, .. } => self.bind(&Pattern::Ident(name.clone(), value.span()), value, resolve),
                    _ => {}
                }
            }
        }
        for_each_child(e, &mut |c| self.scan_bindings(c, resolve));
    }
}

/// The names bound anywhere inside `e`: locals, parameters of nested functions, and the bindings of
/// patterns.
pub(super) fn bound_names(e: &Expr, out: &mut HashSet<String>) {
    let mut names = Vec::new();
    match e {
        Expr::Block(stmts, ..) => {
            for s in stmts {
                match s {
                    Stmt::Val { pattern, .. } => pattern_names(pattern, &mut names),
                    Stmt::Var { name, .. } | Stmt::Replace { name, .. } => names.push(name.clone()),
                    Stmt::Import { bindings, .. } => names.extend(bindings.iter().map(|b| b.alias.clone().unwrap_or_else(|| b.name.clone()))),
                    _ => {}
                }
            }
        }
        Expr::Function { params, .. } => params.iter().for_each(|p| pattern_names(&p.pattern, &mut names)),
        Expr::Match { arms, .. } => {
            for arm in arms {
                if let MatchPattern::Is(p) | MatchPattern::Has(p) = &arm.pattern {
                    pattern_names(p, &mut names);
                }
            }
        }
        Expr::Is { pattern, .. } | Expr::Has { pattern, .. } => pattern_names(pattern, &mut names),
        _ => {}
    }
    out.extend(names);
    for_each_child(e, &mut |c| bound_names(c, out));
}

/// The values `e` can evaluate to: `e` itself, or the branches of an `if`, `match` or block it is.
pub(in crate::checker) fn each_leaf(e: &Expr, out: &mut Vec<Expr>) {
    each_returned(e, true, &mut |v| out.push(v.clone()));
}

/// Calls `f` with every value a function body can return: its tail values and the operands of its
/// `return`s.
pub(super) fn each_returned(e: &Expr, in_tail: bool, f: &mut dyn FnMut(&Expr)) {
    match e {
        Expr::Function { .. } => {}
        Expr::Return(v, _) => {
            if let Some(v) = v {
                each_returned(v, true, f);
            }
        }
        Expr::Block(stmts, t, ..) => {
            for s in stmts {
                match s {
                    Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => each_returned(value, false, f),
                    Stmt::Expr(x) => each_returned(x, false, f),
                    _ => {}
                }
            }
            each_returned(t, in_tail, f);
        }
        Expr::If { condition, then_branch, else_branch, .. } => {
            each_returned(condition, false, f);
            each_returned(then_branch, in_tail, f);
            each_returned(else_branch, in_tail, f);
        }
        Expr::Match { scrutinee, arms, .. } => {
            each_returned(scrutinee, false, f);
            for arm in arms {
                each_returned(&arm.body, in_tail, f);
            }
        }
        _ => {
            if in_tail {
                f(e);
            }
            for_each_child(e, &mut |c| each_returned(c, false, f));
        }
    }
}

pub(super) fn call_parts(e: &Expr) -> (Option<&str>, Vec<&Expr>) {
    match e {
        Expr::Call { func, args, .. } => (
            match &**func {
                Expr::Ident(n, _) => Some(n.as_str()),
                _ => None,
            },
            args.iter().collect(),
        ),
        Expr::DotCall { receiver, method, args, .. } => {
            let mut all: Vec<&Expr> = vec![receiver];
            all.extend(args.iter().flatten());
            (Some(method.as_str()), all)
        }
        _ => (None, Vec::new()),
    }
}
