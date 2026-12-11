//! Python facts: classes, functions, methods, module constants, imports, calls, bases.

use super::{Builder, Visitor};
use crate::graph::facts::{FileFacts, RefKind, SymbolKind};
use crate::graph::lang::Lang;
use tree_sitter::{Node, Tree};

struct Walker<'a> {
    b: Builder<'a>,
}

pub fn extract(tree: &Tree, source: &[u8]) -> FileFacts {
    let mut walker = Walker {
        b: Builder::new(Lang::Python, source),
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
            "class_definition" => return self.definition(node, scope, depth, SymbolKind::Class),
            "function_definition" => {
                let kind = if self.b.kind_of(scope) == Some(SymbolKind::Class) {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                return self.definition(node, scope, depth, kind);
            }
            "import_statement" => return self.import(node, scope),
            "import_from_statement" => return self.import_from(node, scope),
            "call" => {
                if let Some(function) = node.child_by_field_name("function")
                    && matches!(function.kind(), "identifier" | "attribute")
                {
                    let target = self.b.squeezed(function);
                    self.b.add_ref(RefKind::Call, scope, target, node);
                }
            }
            "assignment" => self.assignment(node, scope),
            _ => {}
        }
        self.children(node, scope, depth);
    }
}

impl Walker<'_> {
    fn definition(&mut self, node: Node, scope: Option<u32>, depth: usize, kind: SymbolKind) {
        let Some(name) = node.child_by_field_name("name") else {
            return self.children(node, scope, depth);
        };
        let name = self.b.text(name);
        let id = self.b.add_symbol(node, name, kind, scope, ".");
        if kind == SymbolKind::Class
            && let Some(bases) = node.child_by_field_name("superclasses")
        {
            let mut cursor = bases.walk();
            for base in bases.named_children(&mut cursor) {
                if matches!(base.kind(), "identifier" | "attribute") {
                    let target = self.b.squeezed(base);
                    self.b.add_ref(RefKind::Inherit, Some(id), target, base);
                } else {
                    self.visit(base, Some(id), depth + 1);
                }
            }
        }
        if let Some(parameters) = node.child_by_field_name("parameters") {
            self.children(parameters, Some(id), depth + 1);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.children(body, Some(id), depth + 1);
        }
    }

    /// Module constants (`UPPER_CASE = …`) and class fields (`name = …`).
    fn assignment(&mut self, node: Node, scope: Option<u32>) {
        let Some(left) = node.child_by_field_name("left") else {
            return;
        };
        if left.kind() != "identifier" {
            return;
        }
        let name = self.b.text(left);
        let kind = match scope {
            None if name.chars().any(|c| c.is_ascii_uppercase())
                && !name.chars().any(|c| c.is_ascii_lowercase()) =>
            {
                SymbolKind::Constant
            }
            Some(s) if self.b.facts.symbols[s as usize].kind == SymbolKind::Class => {
                SymbolKind::Field
            }
            _ => return,
        };
        self.b.add_symbol(node, name, kind, scope, ".");
    }

    fn import(&mut self, node: Node, scope: Option<u32>) {
        let mut cursor = node.walk();
        for child in node.children_by_field_name("name", &mut cursor) {
            let target = match child.kind() {
                "aliased_import" => child.child_by_field_name("name"),
                _ => Some(child),
            };
            if let Some(target) = target {
                let target = self.b.squeezed(target);
                self.b.add_ref(RefKind::Import, scope, target, node);
            }
        }
    }

    fn import_from(&mut self, node: Node, scope: Option<u32>) {
        let Some(module) = node.child_by_field_name("module_name") else {
            return;
        };
        let module_name = self.b.squeezed(module);
        let prefix = if module_name.ends_with('.') {
            module_name.clone()
        } else {
            format!("{module_name}.")
        };
        if !module_name.chars().all(|c| c == '.') {
            self.b.add_ref(RefKind::Import, scope, module_name, node);
        }
        let mut cursor = node.walk();
        for child in node.children_by_field_name("name", &mut cursor) {
            let name = match child.kind() {
                "aliased_import" => child.child_by_field_name("name"),
                _ => Some(child),
            };
            if let Some(name) = name {
                let target = format!("{prefix}{}", self.b.squeezed(name));
                self.b.add_ref(RefKind::Import, scope, target, node);
            }
        }
    }
}
