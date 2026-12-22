use crate::registry::KnowledgeBase;
use eu5_parser::{NodeItem, PdxOp, PdxValue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use utoipa::ToSchema;

const MIN_FIXED: f64 = -92_233_720_368_547.758_08;
const MAX_FIXED: f64 = 92_233_720_368_547.758_07;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FormulaKind {
    Static,
    Formula,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ExprAst {
    Number(f64),
    Bool(bool),
    Define(String),
    Symbol(String),
    InlineMath(String),
    #[schema(value_type = Vec<Object>)]
    SubFormula(Vec<FormulaOp>),
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConditionAst {
    Comparison {
        key: String,
        op: String,
        value: String,
    },
    And {
        #[schema(value_type = Vec<Object>)]
        items: Vec<ConditionAst>,
    },
    Or {
        #[schema(value_type = Vec<Object>)]
        items: Vec<ConditionAst>,
    },
    Not {
        #[schema(value_type = Vec<Object>)]
        items: Vec<ConditionAst>,
    },
    Raw {
        key: String,
        raw: serde_json::Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConditionalBranch {
    pub limit: Vec<ConditionAst>,
    #[schema(value_type = Vec<Object>)]
    pub ops: Vec<FormulaOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FormulaOp {
    SetValue {
        expr: ExprAst,
        desc_key: Option<String>,
    },
    Add {
        expr: ExprAst,
        desc_key: Option<String>,
    },
    Subtract {
        expr: ExprAst,
        desc_key: Option<String>,
    },
    Multiply {
        expr: ExprAst,
        desc_key: Option<String>,
    },
    Divide {
        expr: ExprAst,
        desc_key: Option<String>,
    },
    Modulo {
        expr: ExprAst,
        desc_key: Option<String>,
    },
    Min {
        expr: ExprAst,
    },
    Max {
        expr: ExprAst,
    },
    Round,
    Floor,
    Ceiling,
    RoundTo {
        expr: ExprAst,
    },
    FixedRange {
        min: Box<ExprAst>,
        max: Box<ExprAst>,
    },
    SubBlock {
        math_op: String,
        desc_key: Option<String>,
        desc_zh: Option<String>,
        desc_en: Option<String>,
        #[schema(value_type = Vec<Object>)]
        ops: Vec<FormulaOp>,
    },
    Conditional {
        branches: Vec<ConditionalBranch>,
        #[schema(value_type = Vec<Object>)]
        else_ops: Vec<FormulaOp>,
    },
    SaveTemp {
        name: String,
        #[schema(value_type = Vec<Object>)]
        ops: Vec<FormulaOp>,
    },
    UnparsedOp {
        key: String,
        raw: serde_json::Value,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct FormulaDeps {
    pub defines: Vec<String>,
    pub symbols: Vec<String>,
    pub conditions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FormulaDef {
    pub id: String,
    pub name_zh: Option<String>,
    pub name_en: Option<String>,
    pub source_file: String,
    pub kind: FormulaKind,
    pub ops: Vec<FormulaOp>,
    pub deps: FormulaDeps,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct EvalContext {
    #[serde(default)]
    pub vars: HashMap<String, f64>,
    #[serde(default)]
    pub flags: HashMap<String, bool>,
    #[serde(default)]
    pub scopes: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EvalTraceStep {
    pub op: String,
    pub desc_key: Option<String>,
    pub desc_zh: Option<String>,
    pub desc_en: Option<String>,
    pub before: f64,
    pub operand: Option<f64>,
    pub delta: f64,
    pub after: f64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EvalResult {
    pub formula_id: String,
    pub final_value: f64,
    pub steps: Vec<EvalTraceStep>,
    pub unresolved_symbols: Vec<String>,
}

pub fn compile_formula(
    id: &str,
    value: &PdxValue,
    source_file: &str,
    constants: &BTreeMap<String, PdxValue>,
    kb_loc: &eu5_parser::LocStore,
) -> FormulaDef {
    let mut deps = FormulaDeps::default();
    let (kind, ops) = match value {
        PdxValue::Block(items) => (
            FormulaKind::Formula,
            compile_ops(items, constants, kb_loc, &mut deps),
        ),
        other => {
            let expr = compile_expr(other, constants, kb_loc, &mut deps);
            (
                FormulaKind::Static,
                vec![FormulaOp::SetValue {
                    expr,
                    desc_key: None,
                }],
            )
        }
    };

    deps.defines.sort();
    deps.defines.dedup();
    deps.symbols.sort();
    deps.symbols.dedup();
    deps.conditions.sort();
    deps.conditions.dedup();

    FormulaDef {
        id: id.to_string(),
        name_zh: kb_loc.get_clean_zh(id),
        name_en: kb_loc.get_clean_en(id),
        source_file: source_file.to_string(),
        kind,
        ops,
        deps,
    }
}

fn compile_expr(
    val: &PdxValue,
    constants: &BTreeMap<String, PdxValue>,
    loc: &eu5_parser::LocStore,
    deps: &mut FormulaDeps,
) -> ExprAst {
    match val {
        PdxValue::Int(i) => ExprAst::Number(*i as f64),
        PdxValue::Float(f) => ExprAst::Number(*f),
        PdxValue::Bool(b) => ExprAst::Bool(*b),
        PdxValue::InlineMath(m) => ExprAst::InlineMath(m.clone()),
        PdxValue::Ident(s) | PdxValue::Str(s) => {
            if s.starts_with('@') {
                if let Some(cv) = constants.get(s) {
                    if let Some(num) = cv.as_f64() {
                        return ExprAst::Number(num);
                    }
                    if let Some(b) = cv.as_bool() {
                        return ExprAst::Bool(b);
                    }
                }
            }
            if s.starts_with("define:") {
                deps.defines.push(s.clone());
                ExprAst::Define(s.clone())
            } else if let Ok(num) = s.parse::<f64>() {
                ExprAst::Number(num)
            } else {
                deps.symbols.push(s.clone());
                ExprAst::Symbol(s.clone())
            }
        }
        PdxValue::Block(items) | PdxValue::TaggedBlock { items, .. } => {
            ExprAst::SubFormula(compile_ops(items, constants, loc, deps))
        }
    }
}

fn compile_conditions(items: &[NodeItem], deps: &mut FormulaDeps) -> Vec<ConditionAst> {
    let mut out = Vec::new();
    for item in items {
        if let NodeItem::Entry { key, op, value } = item {
            match key.as_str() {
                "AND" | "and" => {
                    if let Some(sub) = value.as_block() {
                        out.push(ConditionAst::And {
                            items: compile_conditions(sub, deps),
                        });
                        continue;
                    }
                }
                "OR" | "or" => {
                    if let Some(sub) = value.as_block() {
                        out.push(ConditionAst::Or {
                            items: compile_conditions(sub, deps),
                        });
                        continue;
                    }
                }
                "NOT" | "not" | "NOR" | "nor" => {
                    if let Some(sub) = value.as_block() {
                        out.push(ConditionAst::Not {
                            items: compile_conditions(sub, deps),
                        });
                        continue;
                    }
                }
                _ => {}
            }
            deps.conditions.push(key.clone());
            if let Some(txt) = value.as_text() {
                out.push(ConditionAst::Comparison {
                    key: key.clone(),
                    op: op.as_str().to_string(),
                    value: txt.to_string(),
                });
            } else if let Some(b) = value.as_bool() {
                out.push(ConditionAst::Comparison {
                    key: key.clone(),
                    op: op.as_str().to_string(),
                    value: if b { "yes".into() } else { "no".into() },
                });
            } else if let Some(n) = value.as_f64() {
                out.push(ConditionAst::Comparison {
                    key: key.clone(),
                    op: op.as_str().to_string(),
                    value: n.to_string(),
                });
            } else {
                out.push(ConditionAst::Raw {
                    key: key.clone(),
                    raw: value.to_json(),
                });
            }
        }
    }
    out
}

fn is_desc_block(items: &[NodeItem]) -> bool {
    items.iter().any(|it| {
        matches!(
            it,
            NodeItem::Entry { key, .. } if key == "desc" || key == "format"
        )
    })
}

fn compile_ops(
    items: &[NodeItem],
    constants: &BTreeMap<String, PdxValue>,
    loc: &eu5_parser::LocStore,
    deps: &mut FormulaDeps,
) -> Vec<FormulaOp> {
    let mut ops = Vec::new();
    let mut i = 0usize;

    while i < items.len() {
        let NodeItem::Entry { key, op: _, value } = &items[i] else {
            i += 1;
            continue;
        };

        match key.as_str() {
            "desc" | "format" => {
                i += 1;
            }
            "value" | "add" | "subtract" | "multiply" | "divide" | "modulo" => {
                if let PdxValue::Block(sub_items) = value {
                    if is_desc_block(sub_items) || sub_items.len() > 1 {
                        let desc_key = sub_items.iter().find_map(|it| match it {
                            NodeItem::Entry {
                                key: k,
                                op: PdxOp::Eq,
                                value: v,
                            } if k == "desc" => v.as_text().map(|s| s.to_string()),
                            _ => None,
                        });
                        let desc_zh = desc_key.as_deref().and_then(|k| loc.get_clean_zh(k));
                        let desc_en = desc_key.as_deref().and_then(|k| loc.get_clean_en(k));
                        let sub_ops = compile_ops(sub_items, constants, loc, deps);
                        ops.push(FormulaOp::SubBlock {
                            math_op: key.clone(),
                            desc_key,
                            desc_zh,
                            desc_en,
                            ops: sub_ops,
                        });
                        i += 1;
                        continue;
                    }
                }
                let expr = compile_expr(value, constants, loc, deps);
                let op = match key.as_str() {
                    "value" => FormulaOp::SetValue {
                        expr,
                        desc_key: None,
                    },
                    "add" => FormulaOp::Add {
                        expr,
                        desc_key: None,
                    },
                    "subtract" => FormulaOp::Subtract {
                        expr,
                        desc_key: None,
                    },
                    "multiply" => FormulaOp::Multiply {
                        expr,
                        desc_key: None,
                    },
                    "divide" => FormulaOp::Divide {
                        expr,
                        desc_key: None,
                    },
                    _ => FormulaOp::Modulo {
                        expr,
                        desc_key: None,
                    },
                };
                ops.push(op);
                i += 1;
            }
            "min" => {
                ops.push(FormulaOp::Min {
                    expr: compile_expr(value, constants, loc, deps),
                });
                i += 1;
            }
            "max" => {
                ops.push(FormulaOp::Max {
                    expr: compile_expr(value, constants, loc, deps),
                });
                i += 1;
            }
            "round" => {
                if value.as_bool() == Some(true) {
                    ops.push(FormulaOp::Round);
                }
                i += 1;
            }
            "floor" => {
                if value.as_bool() == Some(true) {
                    ops.push(FormulaOp::Floor);
                }
                i += 1;
            }
            "ceiling" => {
                if value.as_bool() == Some(true) {
                    ops.push(FormulaOp::Ceiling);
                }
                i += 1;
            }
            "round_to" => {
                ops.push(FormulaOp::RoundTo {
                    expr: compile_expr(value, constants, loc, deps),
                });
                i += 1;
            }
            "fixed_range" => {
                if let Some(sub) = value.as_block() {
                    let min_e = sub
                        .iter()
                        .find_map(|it| match it {
                            NodeItem::Entry { key: k, value: v, .. } if k == "min" => {
                                Some(compile_expr(v, constants, loc, deps))
                            }
                            _ => None,
                        })
                        .unwrap_or(ExprAst::Number(0.0));
                    let max_e = sub
                        .iter()
                        .find_map(|it| match it {
                            NodeItem::Entry { key: k, value: v, .. } if k == "max" => {
                                Some(compile_expr(v, constants, loc, deps))
                            }
                            _ => None,
                        })
                        .unwrap_or(ExprAst::Number(0.0));
                    ops.push(FormulaOp::FixedRange {
                        min: Box::new(min_e),
                        max: Box::new(max_e),
                    });
                }
                i += 1;
            }
            "if" => {
                let mut branches = Vec::new();
                let mut else_ops = Vec::new();
                branches.push(compile_branch(value, constants, loc, deps));
                i += 1;
                while i < items.len() {
                    match &items[i] {
                        NodeItem::Entry {
                            key: nk,
                            value: nv,
                            ..
                        } if nk == "else_if" => {
                            branches.push(compile_branch(nv, constants, loc, deps));
                            i += 1;
                        }
                        NodeItem::Entry {
                            key: nk,
                            value: nv,
                            ..
                        } if nk == "else" => {
                            if let Some(sub) = nv.as_block() {
                                else_ops = compile_ops(sub, constants, loc, deps);
                            }
                            i += 1;
                            break;
                        }
                        _ => break,
                    }
                }
                ops.push(FormulaOp::Conditional { branches, else_ops });
            }
            "save_temporary_value_as" => {
                if let Some(sub) = value.as_block() {
                    let name = sub
                        .iter()
                        .find_map(|it| match it {
                            NodeItem::Entry { key: k, value: v, .. } if k == "name" => {
                                v.as_text().map(|s| s.to_string())
                            }
                            _ => None,
                        })
                        .unwrap_or_default();
                    let inner: Vec<_> = sub
                        .iter()
                        .filter(|it| {
                            !matches!(it, NodeItem::Entry { key: k, .. } if k == "name")
                        })
                        .cloned()
                        .collect();
                    let sub_ops = compile_ops(&inner, constants, loc, deps);
                    ops.push(FormulaOp::SaveTemp { name, ops: sub_ops });
                }
                i += 1;
            }
            other => {
                ops.push(FormulaOp::UnparsedOp {
                    key: other.to_string(),
                    raw: value.to_json(),
                });
                i += 1;
            }
        }
    }

    ops
}

fn compile_branch(
    val: &PdxValue,
    constants: &BTreeMap<String, PdxValue>,
    loc: &eu5_parser::LocStore,
    deps: &mut FormulaDeps,
) -> ConditionalBranch {
    let Some(sub) = val.as_block() else {
        return ConditionalBranch {
            limit: Vec::new(),
            ops: Vec::new(),
        };
    };
    let mut limit = Vec::new();
    let mut body_items = Vec::new();
    for it in sub {
        match it {
            NodeItem::Entry { key, value, .. } if key == "limit" => {
                if let Some(li) = value.as_block() {
                    limit = compile_conditions(li, deps);
                }
            }
            other => body_items.push(other.clone()),
        }
    }
    ConditionalBranch {
        limit,
        ops: compile_ops(&body_items, constants, loc, deps),
    }
}

pub fn evaluate_formula(id: &str, ctx: &EvalContext, kb: &KnowledgeBase) -> Option<EvalResult> {
    let def = kb.formulas.get(id)?;
    let mut unresolved = BTreeSet::new();
    let mut steps = Vec::new();
    let mut temps = HashMap::new();
    let mut visiting = BTreeSet::new();
    visiting.insert(id.to_string());

    let raw_val = eval_ops(
        &def.ops,
        0.0,
        ctx,
        kb,
        &mut temps,
        &mut visiting,
        &mut steps,
        &mut unresolved,
    );
    let clamped = raw_val.clamp(MIN_FIXED, MAX_FIXED);

    Some(EvalResult {
        formula_id: id.to_string(),
        final_value: round5(clamped),
        steps,
        unresolved_symbols: unresolved.into_iter().collect(),
    })
}

fn round5(v: f64) -> f64 {
    (v * 100_000.0).round() / 100_000.0
}

#[allow(clippy::too_many_arguments)]
fn eval_ops(
    ops: &[FormulaOp],
    initial: f64,
    ctx: &EvalContext,
    kb: &KnowledgeBase,
    temps: &mut HashMap<String, f64>,
    visiting: &mut BTreeSet<String>,
    steps: &mut Vec<EvalTraceStep>,
    unresolved: &mut BTreeSet<String>,
) -> f64 {
    let mut acc = initial;

    for op in ops {
        match op {
            FormulaOp::SetValue { expr, desc_key } => {
                let operand = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                acc = operand;
                steps.push(EvalTraceStep {
                    op: "value".into(),
                    desc_key: desc_key.clone(),
                    desc_zh: desc_key.as_deref().and_then(|k| kb.loc.get_clean_zh(k)),
                    desc_en: desc_key.as_deref().and_then(|k| kb.loc.get_clean_en(k)),
                    before: round5(before),
                    operand: Some(round5(operand)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Add { expr, desc_key } => {
                let operand = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                acc += operand;
                steps.push(EvalTraceStep {
                    op: "add".into(),
                    desc_key: desc_key.clone(),
                    desc_zh: desc_key.as_deref().and_then(|k| kb.loc.get_clean_zh(k)),
                    desc_en: desc_key.as_deref().and_then(|k| kb.loc.get_clean_en(k)),
                    before: round5(before),
                    operand: Some(round5(operand)),
                    delta: round5(operand),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Subtract { expr, desc_key } => {
                let operand = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                acc -= operand;
                steps.push(EvalTraceStep {
                    op: "subtract".into(),
                    desc_key: desc_key.clone(),
                    desc_zh: desc_key.as_deref().and_then(|k| kb.loc.get_clean_zh(k)),
                    desc_en: desc_key.as_deref().and_then(|k| kb.loc.get_clean_en(k)),
                    before: round5(before),
                    operand: Some(round5(operand)),
                    delta: round5(-operand),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Multiply { expr, desc_key } => {
                let operand = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                acc *= operand;
                steps.push(EvalTraceStep {
                    op: "multiply".into(),
                    desc_key: desc_key.clone(),
                    desc_zh: desc_key.as_deref().and_then(|k| kb.loc.get_clean_zh(k)),
                    desc_en: desc_key.as_deref().and_then(|k| kb.loc.get_clean_en(k)),
                    before: round5(before),
                    operand: Some(round5(operand)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Divide { expr, desc_key } => {
                let operand = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                let note = if operand.abs() < f64::EPSILON {
                    Some("division_by_zero_guarded".to_string())
                } else {
                    acc /= operand;
                    None
                };
                steps.push(EvalTraceStep {
                    op: "divide".into(),
                    desc_key: desc_key.clone(),
                    desc_zh: desc_key.as_deref().and_then(|k| kb.loc.get_clean_zh(k)),
                    desc_en: desc_key.as_deref().and_then(|k| kb.loc.get_clean_en(k)),
                    before: round5(before),
                    operand: Some(round5(operand)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note,
                });
            }
            FormulaOp::Modulo { expr, desc_key } => {
                let operand = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                let note = if operand.abs() < f64::EPSILON {
                    Some("modulo_by_zero_guarded".to_string())
                } else {
                    acc %= operand;
                    None
                };
                steps.push(EvalTraceStep {
                    op: "modulo".into(),
                    desc_key: desc_key.clone(),
                    desc_zh: desc_key.as_deref().and_then(|k| kb.loc.get_clean_zh(k)),
                    desc_en: desc_key.as_deref().and_then(|k| kb.loc.get_clean_en(k)),
                    before: round5(before),
                    operand: Some(round5(operand)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note,
                });
            }
            FormulaOp::Min { expr } => {
                let bound = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                if acc < bound {
                    acc = bound;
                }
                steps.push(EvalTraceStep {
                    op: "min".into(),
                    desc_key: None,
                    desc_zh: None,
                    desc_en: None,
                    before: round5(before),
                    operand: Some(round5(bound)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Max { expr } => {
                let bound = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                if acc > bound {
                    acc = bound;
                }
                steps.push(EvalTraceStep {
                    op: "max".into(),
                    desc_key: None,
                    desc_zh: None,
                    desc_en: None,
                    before: round5(before),
                    operand: Some(round5(bound)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Round => {
                let before = acc;
                acc = acc.round();
                steps.push(EvalTraceStep {
                    op: "round".into(),
                    desc_key: None,
                    desc_zh: None,
                    desc_en: None,
                    before: round5(before),
                    operand: None,
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Floor => {
                let before = acc;
                acc = acc.floor();
                steps.push(EvalTraceStep {
                    op: "floor".into(),
                    desc_key: None,
                    desc_zh: None,
                    desc_en: None,
                    before: round5(before),
                    operand: None,
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::Ceiling => {
                let before = acc;
                acc = acc.ceil();
                steps.push(EvalTraceStep {
                    op: "ceiling".into(),
                    desc_key: None,
                    desc_zh: None,
                    desc_en: None,
                    before: round5(before),
                    operand: None,
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::RoundTo { expr } => {
                let step = eval_expr(expr, ctx, kb, temps, visiting, unresolved);
                let before = acc;
                if step.abs() >= f64::EPSILON {
                    acc = (acc / step).round() * step;
                }
                steps.push(EvalTraceStep {
                    op: "round_to".into(),
                    desc_key: None,
                    desc_zh: None,
                    desc_en: None,
                    before: round5(before),
                    operand: Some(round5(step)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: None,
                });
            }
            FormulaOp::FixedRange { min, max } => {
                let lo = eval_expr(min, ctx, kb, temps, visiting, unresolved);
                let hi = eval_expr(max, ctx, kb, temps, visiting, unresolved);
                let mid = (lo + hi) * 0.5;
                let before = acc;
                acc = mid;
                steps.push(EvalTraceStep {
                    op: "fixed_range".into(),
                    desc_key: None,
                    desc_zh: None,
                    desc_en: None,
                    before: round5(before),
                    operand: Some(round5(mid)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: Some(format!("midpoint of [{lo}, {hi}]")),
                });
            }
            FormulaOp::SubBlock {
                math_op,
                desc_key,
                desc_zh,
                desc_en,
                ops: sub_ops,
            } => {
                let mut sub_steps = Vec::new();
                let sub_val = eval_ops(sub_ops, 0.0, ctx, kb, temps, visiting, &mut sub_steps, unresolved);
                let before = acc;
                match math_op.as_str() {
                    "value" => acc = sub_val,
                    "add" => acc += sub_val,
                    "subtract" => acc -= sub_val,
                    "multiply" => acc *= sub_val,
                    "divide" => {
                        if sub_val.abs() >= f64::EPSILON {
                            acc /= sub_val;
                        }
                    }
                    "modulo" => {
                        if sub_val.abs() >= f64::EPSILON {
                            acc %= sub_val;
                        }
                    }
                    _ => {}
                }
                steps.push(EvalTraceStep {
                    op: math_op.clone(),
                    desc_key: desc_key.clone(),
                    desc_zh: desc_zh.clone(),
                    desc_en: desc_en.clone(),
                    before: round5(before),
                    operand: Some(round5(sub_val)),
                    delta: round5(acc - before),
                    after: round5(acc),
                    note: Some("sub_block".into()),
                });
            }
            FormulaOp::Conditional { branches, else_ops } => {
                let mut matched = false;
                for b in branches {
                    if eval_conditions(&b.limit, ctx, unresolved) {
                        acc = eval_ops(&b.ops, acc, ctx, kb, temps, visiting, steps, unresolved);
                        matched = true;
                        break;
                    }
                }
                if !matched && !else_ops.is_empty() {
                    acc = eval_ops(else_ops, acc, ctx, kb, temps, visiting, steps, unresolved);
                }
            }
            FormulaOp::SaveTemp { name, ops: sub_ops } => {
                let mut sub_steps = Vec::new();
                let val = eval_ops(sub_ops, 0.0, ctx, kb, temps, visiting, &mut sub_steps, unresolved);
                if !name.is_empty() {
                    temps.insert(name.clone(), val);
                }
            }
            FormulaOp::UnparsedOp { key, .. } => {
                unresolved.insert(key.clone());
            }
        }
    }

    acc
}

#[allow(clippy::too_many_arguments)]
fn eval_expr(
    expr: &ExprAst,
    ctx: &EvalContext,
    kb: &KnowledgeBase,
    temps: &mut HashMap<String, f64>,
    visiting: &mut BTreeSet<String>,
    unresolved: &mut BTreeSet<String>,
) -> f64 {
    match expr {
        ExprAst::Number(n) => *n,
        ExprAst::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        ExprAst::Define(d) => {
            if let Some(v) = kb.resolve_define_f64(d) {
                v
            } else {
                unresolved.insert(d.clone());
                0.0
            }
        }
        ExprAst::Symbol(sym) => {
            if let Some(&v) = ctx.vars.get(sym) {
                return v;
            }
            if let Some(&v) = temps.get(sym) {
                return v;
            }
            if let Some(bare) = sym.strip_prefix("scope:") {
                if let Some(&v) = ctx.vars.get(bare).or_else(|| temps.get(bare)) {
                    return v;
                }
            }
            if let Some(sub_def) = kb.formulas.get(sym) {
                if visiting.insert(sym.clone()) {
                    let mut dummy = Vec::new();
                    let v = eval_ops(&sub_def.ops, 0.0, ctx, kb, temps, visiting, &mut dummy, unresolved);
                    visiting.remove(sym);
                    return v;
                }
            }
            unresolved.insert(sym.clone());
            0.0
        }
        ExprAst::InlineMath(m) => {
            unresolved.insert(m.clone());
            0.0
        }
        ExprAst::SubFormula(ops) => {
            let mut dummy = Vec::new();
            eval_ops(ops, 0.0, ctx, kb, temps, visiting, &mut dummy, unresolved)
        }
    }
}

fn eval_conditions(
    conds: &[ConditionAst],
    ctx: &EvalContext,
    unresolved: &mut BTreeSet<String>,
) -> bool {
    for c in conds {
        if !eval_condition(c, ctx, unresolved) {
            return false;
        }
    }
    true
}

fn eval_condition(
    cond: &ConditionAst,
    ctx: &EvalContext,
    unresolved: &mut BTreeSet<String>,
) -> bool {
    match cond {
        ConditionAst::And { items } => items.iter().all(|c| eval_condition(c, ctx, unresolved)),
        ConditionAst::Or { items } => items.iter().any(|c| eval_condition(c, ctx, unresolved)),
        ConditionAst::Not { items } => !items.iter().all(|c| eval_condition(c, ctx, unresolved)),
        ConditionAst::Comparison { key, op, value } => {
            // 1. Check scope map (e.g., location_rank ?= location_rank:city or location_rank = city)
            if let Some(actual) = ctx.scopes.get(key) {
                let target_short = value.split_once(':').map(|(_, r)| r).unwrap_or(value.as_str());
                let actual_short = actual.split_once(':').map(|(_, r)| r).unwrap_or(actual.as_str());
                return match op.as_str() {
                    "=" | "?=" => actual == value || actual_short == target_short,
                    "!=" => actual != value && actual_short != target_short,
                    _ => false,
                };
            }
            // 1b. Predicate-style flags (e.g., has_variable = extra_levels_clothmaker_variable)
            let is_bool_literal = matches!(value.as_str(), "yes" | "no" | "true" | "false" | "0" | "1");
            if !is_bool_literal {
                let composite = format!("{key}:{value}");
                if let Some(&actual_b) = ctx.flags.get(&composite).or_else(|| ctx.flags.get(value)) {
                    return match op.as_str() {
                        "=" | "?=" => actual_b,
                        "!=" => !actual_b,
                        _ => false,
                    };
                }
            }
            // 2. Check bool flags
            if let Some(&actual_b) = ctx.flags.get(key) {
                let target_b = matches!(value.as_str(), "yes" | "true" | "1");
                return match op.as_str() {
                    "=" | "?=" => actual_b == target_b,
                    "!=" => actual_b != target_b,
                    _ => false,
                };
            }
            // 3. Check numeric vars
            if let Some(&actual_n) = ctx.vars.get(key) {
                if let Ok(target_n) = value.parse::<f64>() {
                    return match op.as_str() {
                        "=" | "?=" => (actual_n - target_n).abs() < 1e-9,
                        "!=" => (actual_n - target_n).abs() >= 1e-9,
                        "<" => actual_n < target_n,
                        "<=" => actual_n <= target_n,
                        ">" => actual_n > target_n,
                        ">=" => actual_n >= target_n,
                        _ => false,
                    };
                }
            }
            unresolved.insert(format!("cond:{key}"));
            false
        }
        ConditionAst::Raw { key, .. } => {
            unresolved.insert(format!("cond:{key}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::DefineEntry;
    use eu5_parser::{parse_pdx_str, LocStore};

    fn load_formula_into_kb(kb: &mut KnowledgeBase, src: &str) {
        let doc = parse_pdx_str(src, "test_sv.txt");
        for (id, _, val) in doc.entries() {
            let f = compile_formula(id, val, "test_sv.txt", &doc.constants, &kb.loc);
            kb.formulas.insert(id.to_string(), f);
        }
    }

    #[test]
    fn evaluates_all_math_ops_conditionals_defines_and_guards() {
        let mut kb = KnowledgeBase::default();
        kb.loc = LocStore::new("simp_chinese", "english");
        kb.loc.primary.insert("BASE_KEY".into(), "基础值".into());
        kb.defines.entry("NTest".into()).or_default().insert(
            "BONUS".into(),
            DefineEntry {
                section: "NTest".into(),
                key: "BONUS".into(),
                value: serde_json::json!(4.0),
                source_file: "00_defines.txt".into(),
            },
        );

        let src = "\
static_val = 2.5\n\
cyc_a = { add = cyc_b }\n\
cyc_b = { add = cyc_a add = 3 }\n\
full_math = {\n\
  add = { desc = \"BASE_KEY\" value = 10 }\n\
  add = define:NTest|BONUS\n\
  subtract = static_val\n\
  multiply = 2\n\
  divide = 2\n\
  divide = 0\n\
  modulo = 10\n\
  modulo = 0\n\
  save_temporary_value_as = { name = tmp value = 2 }\n\
  add = tmp\n\
  if = {\n\
    limit = { AND = { flag_a = yes NOT = { flag_b = yes } } }\n\
    add = 1.26\n\
  }\n\
  else_if = { limit = { OR = { flag_c = yes } } add = 50 }\n\
  else = { add = 99 }\n\
  round = yes\n\
  ceiling = yes\n\
  floor = yes\n\
  round_to = 5\n\
  round_to = 0\n\
  min = 0\n\
  max = 100\n\
  add = unknown_sym\n\
}\n\
range_f = { fixed_range = { min = 2 max = 6 } }\n\
huge_f = { value = 9999999999999999 }\n";
        load_formula_into_kb(&mut kb, src);

        // Static formula
        assert_eq!(evaluate_formula("static_val", &EvalContext::default(), &kb).unwrap().final_value, 2.5);

        // Full math + guards + conditionals + temp + define + unresolved
        let mut ctx = EvalContext::default();
        ctx.flags.insert("flag_a".into(), true);
        ctx.flags.insert("flag_b".into(), false);
        let res = evaluate_formula("full_math", &ctx, &kb).unwrap();
        // (10 + 4 - 2.5) * 2 / 2 = 11.5; % 10 = 1.5; + tmp(2) = 3.5; + 1.26 = 4.76; round=5; round_to 5=5
        assert_eq!(res.final_value, 5.0);
        assert!(res.steps.iter().any(|s| s.desc_zh.as_deref() == Some("基础值")));
        assert!(res.steps.iter().any(|s| s.note.as_deref() == Some("division_by_zero_guarded")));
        assert!(res.steps.iter().any(|s| s.note.as_deref() == Some("modulo_by_zero_guarded")));
        assert!(res.unresolved_symbols.contains(&"unknown_sym".to_string()));

        // Fixed range midpoint
        assert_eq!(evaluate_formula("range_f", &EvalContext::default(), &kb).unwrap().final_value, 4.0);

        // Cycle guard terminates without stack overflow
        let cyc = evaluate_formula("cyc_a", &EvalContext::default(), &kb).unwrap();
        assert_eq!(cyc.final_value, 3.0);

        // 5-decimal fixed-point clamping
        let huge = evaluate_formula("huge_f", &EvalContext::default(), &kb).unwrap();
        assert_eq!(huge.final_value, MAX_FIXED);

        // Missing formula returns None
        assert!(evaluate_formula("does_not_exist", &EvalContext::default(), &kb).is_none());
    }

    #[test]
    fn table_driven_guild_max_level_all_branches_and_boundaries() {
        let mut kb = KnowledgeBase::default();
        // Verbatim EU5 1.4.10 in_game/common/script_values/building_caps.txt :: guild_max_level
        let src = r#"
guild_max_level = {
	add = { desc = "BUILDING_LEVEL_BASE" value = 1 }
	add = { desc = "BUILDING_LEVEL_DEVELOPMENT" value = development multiply = 0.1 }
	add = { desc = "BUILDING_LEVEL_POPULATION" value = population multiply = 0.05 }
	if = {
		limit = { location_rank ?= location_rank:city }
		add = { desc = "BUILDING_LEVEL_IS_CITY" value = 5 }
	}
	if = {
		limit = { location_rank ?= location_rank:megalopolis }
		add = { desc = "BUILDING_LEVEL_IS_MEGAPOLIS" value = 10 }
	}
	if = {
		limit = {
			location_rank ?= location_rank:rural_settlement
			has_variable = extra_levels_clothmaker_variable
		}
		add = { desc = "[ShowMissionTaskName('mission_cloth_makers')]" value = 2 }
	}
	if = {
		limit = { market_access < 0.75 }
		multiply = { desc = "BUILDING_LEVEL_LOW_MARKET_ACCESS_PENALTY" value = market_access add = 0.25 }
	}
	min = 1
}
"#;
        load_formula_into_kb(&mut kb, src);

        // (name, dev, pop_k, ma, rank, extra_var, expected_final, expected_floor, expect_unresolved_empty)
        // All expected_final values are independently hand-derived from the algebraic formula above.
        let cases: Vec<(&str, f64, f64, f64, &str, Option<(&str, bool)>, f64, i64, bool)> = vec![
            ("town_base", 10.0, 20.0, 1.0, "location_rank:town", None, 3.0, 3, true),
            ("city_bonus", 10.0, 20.0, 1.0, "location_rank:city", None, 8.0, 8, true),
            ("megalopolis_bonus", 10.0, 20.0, 1.0, "location_rank:megalopolis", None, 13.0, 13, true),
            ("city_with_low_ma", 10.0, 20.0, 0.50, "location_rank:city", None, 6.0, 6, true),
            ("megalopolis_with_low_ma", 0.0, 0.0, 0.25, "location_rank:megalopolis", None, 5.5, 5, true),
            ("rural_clothmaker_bare_true", 10.0, 20.0, 1.0, "location_rank:rural_settlement", Some(("extra_levels_clothmaker_variable", true)), 5.0, 5, true),
            ("rural_clothmaker_composite_low_ma", 0.0, 0.0, 0.50, "location_rank:rural_settlement", Some(("has_variable:extra_levels_clothmaker_variable", true)), 2.25, 2, true),
            ("rural_clothmaker_false", 10.0, 20.0, 1.0, "location_rank:rural_settlement", Some(("extra_levels_clothmaker_variable", false)), 3.0, 3, true),
            ("town_ignores_clothmaker_var", 10.0, 20.0, 1.0, "location_rank:town", Some(("extra_levels_clothmaker_variable", true)), 3.0, 3, true),
            ("city_ignores_clothmaker_var", 0.0, 0.0, 1.0, "location_rank:city", Some(("extra_levels_clothmaker_variable", true)), 6.0, 6, true),
            ("ma_exact_0_75_no_penalty", 10.0, 20.0, 0.75, "location_rank:town", None, 3.0, 3, true),
            ("ma_just_below_0_75_penalty", 10.0, 20.0, 0.74999, "location_rank:town", None, 2.99997, 2, true),
            ("min_1_clamp_zero_ma", 0.0, 0.0, 0.0, "location_rank:rural_settlement", Some(("extra_levels_clothmaker_variable", false)), 1.0, 1, true),
            ("min_1_clamp_negative_dev", -5.0, 0.0, 0.0, "location_rank:rural_settlement", Some(("extra_levels_clothmaker_variable", false)), 1.0, 1, true),
            ("ialophaybo_exact_save", 9.21479, 7.19349, 1.0, "location_rank:town", None, 2.28115, 2, true),
            ("teypana_exact_save_var_false", 9.80055, 4.95450, 0.68755, "location_rank:rural_settlement", Some(("extra_levels_clothmaker_variable", false)), 2.08866, 2, true),
        ];

        for (name, dev, pop_k, ma, rank, extra_var, expected, exp_floor, exp_empty_unres) in cases {
            let mut ctx = EvalContext::default();
            ctx.vars.insert("development".into(), dev);
            ctx.vars.insert("population".into(), pop_k);
            ctx.vars.insert("market_access".into(), ma);
            ctx.scopes.insert("location_rank".into(), rank.into());
            if let Some((k, v)) = extra_var {
                ctx.flags.insert(k.into(), v);
            }
            let res = evaluate_formula("guild_max_level", &ctx, &kb).unwrap();
            assert!(
                (res.final_value - expected).abs() < 1e-5,
                "case {name}: expected {expected}, got {} (steps: {:?})",
                res.final_value,
                res.steps
            );
            assert_eq!(res.final_value.floor() as i64, exp_floor, "case {name} floor");
            if exp_empty_unres {
                assert!(
                    res.unresolved_symbols.is_empty(),
                    "case {name}: expected empty unresolved, got {:?}",
                    res.unresolved_symbols
                );
            }
        }

        // Missing has_variable flag in rural_settlement must report cond:has_variable and skip +2
        let mut ctx_miss = EvalContext::default();
        ctx_miss.vars.insert("development".into(), 0.0);
        ctx_miss.vars.insert("population".into(), 0.0);
        ctx_miss.vars.insert("market_access".into(), 1.0);
        ctx_miss.scopes.insert("location_rank".into(), "location_rank:rural_settlement".into());
        let miss = evaluate_formula("guild_max_level", &ctx_miss, &kb).unwrap();
        assert_eq!(miss.final_value, 1.0);
        assert_eq!(miss.unresolved_symbols, vec!["cond:has_variable".to_string()]);
    }

    #[test]
    fn table_driven_rgo_cap_formulas_and_boundaries() {
        let mut kb = KnowledgeBase::default();
        // Verbatim EU5 1.4.10 in_game/common/script_values/building_caps.txt RGO formulas
        let src = r#"
rural_building_cap = {
	add = { desc = "BUILDING_LEVEL_BASE" value = 1 }
	add = { desc = "BUILDING_LEVEL_DEVELOPMENT" value = development multiply = 0.1 }
	add = { desc = "BUILDING_LEVEL_RGO_MAX" value = max_rgo_workers multiply = 0.5 }
	if = {
		limit = { has_river = yes }
		add = { desc = "BUILDING_LEVEL_HAS_RIVER" value = 1 }
	}
}
plantation_cap = {
	add = { desc = "BUILDING_LEVEL_RGO_MAX" value = max_rgo_workers multiply = 2.0 }
}
estate_building_stackable_level = {
	add = { desc = "BUILDING_LEVEL_BASE" value = 1 }
	add = { desc = "BUILDING_LEVEL_DEVELOPMENT" value = development multiply = 0.1 }
	add = { desc = "BUILDING_LEVEL_RGO_MAX" value = max_rgo_workers multiply = 0.5 }
}
japanese_clan_building_cap = {
	add = { desc = "BUILDING_LEVEL_BASE" value = 1 }
	add = { desc = "BUILDING_LEVEL_DEVELOPMENT" value = development multiply = 0.05 }
	add = { desc = "BUILDING_LEVEL_RGO_MAX" value = max_rgo_workers multiply = 0.2 }
}
"#;
        load_formula_into_kb(&mut kb, src);

        let rural_cases = [
            (0.0, 0.0, false, 1.0, 1),
            (0.0, 0.0, true, 2.0, 2),
            (2.70, 5.0, false, 3.77, 3),
            (2.70, 5.74, false, 4.14, 4),
            (2.70, 5.74, true, 5.14, 5),
            (100.0, 50.0, true, 37.0, 37),
        ];
        for (dev, rgo, river, expected, exp_floor) in rural_cases {
            let mut ctx = EvalContext::default();
            ctx.vars.insert("development".into(), dev);
            ctx.vars.insert("max_rgo_workers".into(), rgo);
            ctx.flags.insert("has_river".into(), river);
            let res = evaluate_formula("rural_building_cap", &ctx, &kb).unwrap();
            assert!((res.final_value - expected).abs() < 1e-5, "rural ({dev},{rgo},{river}) -> {}", res.final_value);
            assert_eq!(res.final_value.floor() as i64, exp_floor);
            assert!(res.unresolved_symbols.is_empty());
        }
        // Missing has_river flag reports cond:has_river
        let mut ctx_no_river = EvalContext::default();
        ctx_no_river.vars.insert("development".into(), 0.0);
        ctx_no_river.vars.insert("max_rgo_workers".into(), 0.0);
        let nr = evaluate_formula("rural_building_cap", &ctx_no_river, &kb).unwrap();
        assert_eq!(nr.final_value, 1.0);
        assert_eq!(nr.unresolved_symbols, vec!["cond:has_river".to_string()]);

        for (rgo, expected) in [(0.0, 0.0), (1.0, 2.0), (5.74, 11.48)] {
            let mut ctx = EvalContext::default();
            ctx.vars.insert("max_rgo_workers".into(), rgo);
            let res = evaluate_formula("plantation_cap", &ctx, &kb).unwrap();
            assert!((res.final_value - expected).abs() < 1e-5);
        }

        for (dev, rgo, expected) in [(0.0, 0.0, 1.0), (10.0, 6.0, 5.0)] {
            let mut ctx = EvalContext::default();
            ctx.vars.insert("development".into(), dev);
            ctx.vars.insert("max_rgo_workers".into(), rgo);
            let res = evaluate_formula("estate_building_stackable_level", &ctx, &kb).unwrap();
            assert!((res.final_value - expected).abs() < 1e-5);
        }

        for (dev, rgo, expected) in [(0.0, 0.0, 1.0), (20.0, 5.0, 3.0)] {
            let mut ctx = EvalContext::default();
            ctx.vars.insert("development".into(), dev);
            ctx.vars.insert("max_rgo_workers".into(), rgo);
            let res = evaluate_formula("japanese_clan_building_cap", &ctx, &kb).unwrap();
            assert!((res.final_value - expected).abs() < 1e-5);
        }
    }
}
