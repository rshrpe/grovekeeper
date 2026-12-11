//! C facts: functions, structs, unions, enums, typedefs, `#include "…"` and calls.

use super::{Builder, Visitor};
use crate::graph::facts::{FileFacts, RefKind, SymbolKind};
use crate::graph::lang::Lang;
use tree_sitter::{Node, Tree};

struct Walker<'a> {
    b: Builder<'a>,
}

pub fn extract(tree: &Tree, source: &[u8]) -> FileFacts {
    let mut walker = Walker {
        b: Builder::new(Lang::C, source),
    };
    walker.visit(tree.root_node(), None, 0);
    walker.b.facts
}

impl Visitor for Walker<'_> {
    fn visit(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        if !self.b.enter(depth) {
            return;
        }
        match node.kind() {
            "function_definition" => {
                let name = node
                    .child_by_field_name("declarator")
                    .and_then(declared_name);
                let Some(name) = name else {
                    return self.children(node, scope, depth);
                };
                let name = self.b.text(name);
                let id = self
                    .b
                    .add_symbol(node, name, SymbolKind::Function, scope, ".");
                // Parameters and body are scanned for calls inside the function.
                return self.children(node, Some(id), depth);
            }
            "struct_specifier" | "union_specifier" => {
                return self.type_body(node, scope, depth, SymbolKind::Struct);
            }
            "enum_specifier" => return self.type_body(node, scope, depth, SymbolKind::Enum),
            "type_definition" => return self.typedef(node, scope, depth),
            "preproc_include" => {
                // `<…>` system headers are ignored.
                if let Some(path) = node.child_by_field_name("path")
                    && path.kind() == "string_literal"
                {
                    let target = self.b.text(path).trim_matches('"').to_string();
                    self.b.add_ref(RefKind::Import, scope, target, node);
                }
                return;
            }
            "call_expression" => {
                if let Some(function) = node.child_by_field_name("function")
                    && function.kind() == "identifier"
                {
                    let target = self.b.text(function);
                    self.b.add_ref(RefKind::Call, scope, target, node);
                }
            }
            _ => {}
        }
        self.children(node, scope, depth);
    }
}

/// The identifier a declarator declares, looking through pointers, arrays and parentheses.
fn declared_name(mut node: Node) -> Option<Node> {
    loop {
        if matches!(
            node.kind(),
            "identifier" | "type_identifier" | "field_identifier"
        ) {
            return Some(node);
        }
        node = match node.child_by_field_name("declarator") {
            Some(inner) => inner,
            None => node.named_child(0)?,
        };
    }
}

impl Walker<'_> {
    /// A named struct, union or enum with a body (forward declarations and uses are not symbols).
    fn type_body(&mut self, node: Node, scope: Option<u32>, depth: usize, kind: SymbolKind) {
        let named = node
            .child_by_field_name("name")
            .filter(|_| node.child_by_field_name("body").is_some());
        let scope = match named {
            Some(name) => {
                let name = self.b.text(name);
                Some(self.b.add_symbol(node, name, kind, scope, "."))
            }
            None => scope,
        };
        self.children(node, scope, depth);
    }

    /// `typedef` names of structs, unions and enums, unless they only repeat the name of the struct or enum they define.
    fn typedef(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let ty = node.child_by_field_name("type");
        if let Some(ty) = ty {
            self.visit(ty, scope, depth + 1);
        }
        let kind = match ty.map(|t| t.kind()) {
            Some("enum_specifier") => SymbolKind::Enum,
            Some("struct_specifier" | "union_specifier") => SymbolKind::Struct,
            _ => return,
        };
        let defined = ty
            .and_then(|t| t.child_by_field_name("name"))
            .map(|n| self.b.text(n));
        let mut cursor = node.walk();
        for declarator in node.children_by_field_name("declarator", &mut cursor) {
            if let Some(name) = declared_name(declarator) {
                let name = self.b.text(name);
                if defined.as_deref() != Some(name.as_str()) {
                    self.b.add_symbol(node, name, kind, scope, ".");
                }
            }
        }
    }
}
