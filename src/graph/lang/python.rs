//! Python facts: classes, functions, methods, module constants, imports, calls, bases.

use crate::graph::facts::{FileFacts, Ref, RefKind, Symbol, SymbolKind};
use crate::graph::lang::{Lang, MAX_DEPTH};
use tree_sitter::{Node, Tree};

struct Walker<'a> {
    source: &'a [u8],
    facts: FileFacts,
}

pub fn extract(tree: &Tree, source: &[u8]) -> FileFacts {
    let mut walker = Walker {
        source,
        facts: FileFacts::empty(Lang::Python),
    };
    walker.visit(tree.root_node(), None, 0);
    walker.facts
}

impl Walker<'_> {
    fn text(&self, node: Node) -> String {
        node.utf8_text(self.source).unwrap_or("").to_string()
    }

    /// Source text of a dotted name or attribute chain with whitespace removed.
    fn dotted(&self, node: Node) -> String {
        self.text(node)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    fn add_ref(&mut self, kind: RefKind, from: Option<u32>, target: String, node: Node) {
        if target.is_empty() {
            return;
        }
        self.facts.refs.push(Ref {
            kind,
            from,
            target,
            line: node.start_position().row as u32 + 1,
        });
    }

    fn add_symbol(
        &mut self,
        node: Node,
        name: String,
        kind: SymbolKind,
        parent: Option<u32>,
    ) -> u32 {
        let qualified = match parent {
            Some(p) => format!("{}.{name}", self.facts.symbols[p as usize].qualified),
            None => name.clone(),
        };
        self.facts.symbols.push(Symbol {
            name,
            qualified,
            kind,
            line_start: node.start_position().row as u32 + 1,
            line_end: node.end_position().row as u32 + 1,
            parent,
        });
        self.facts.symbols.len() as u32 - 1
    }

    fn visit(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        if depth > MAX_DEPTH {
            self.facts.error = Some("parse_error".to_string());
            return;
        }
        match node.kind() {
            "class_definition" => return self.definition(node, scope, depth, SymbolKind::Class),
            "function_definition" => {
                let in_class =
                    scope.is_some_and(|s| self.facts.symbols[s as usize].kind == SymbolKind::Class);
                let kind = if in_class {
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
                    let target = self.dotted(function);
                    self.add_ref(RefKind::Call, scope, target, node);
                }
            }
            "assignment" => self.assignment(node, scope),
            _ => {}
        }
        self.children(node, scope, depth);
    }

    fn children(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.visit(child, scope, depth + 1);
        }
    }

    fn definition(&mut self, node: Node, scope: Option<u32>, depth: usize, kind: SymbolKind) {
        let Some(name) = node.child_by_field_name("name") else {
            return self.children(node, scope, depth);
        };
        let name = self.text(name);
        let id = self.add_symbol(node, name, kind, scope);
        if kind == SymbolKind::Class
            && let Some(bases) = node.child_by_field_name("superclasses")
        {
            let mut cursor = bases.walk();
            for base in bases.named_children(&mut cursor) {
                if matches!(base.kind(), "identifier" | "attribute") {
                    let target = self.dotted(base);
                    self.add_ref(RefKind::Inherit, Some(id), target, base);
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
        let name = self.text(left);
        let kind = match scope {
            None if name.chars().any(|c| c.is_ascii_uppercase())
                && !name.chars().any(|c| c.is_ascii_lowercase()) =>
            {
                SymbolKind::Constant
            }
            Some(s) if self.facts.symbols[s as usize].kind == SymbolKind::Class => {
                SymbolKind::Field
            }
            _ => return,
        };
        self.add_symbol(node, name, kind, scope);
    }

    fn import(&mut self, node: Node, scope: Option<u32>) {
        let mut cursor = node.walk();
        for child in node.children_by_field_name("name", &mut cursor) {
            let target = match child.kind() {
                "aliased_import" => child.child_by_field_name("name"),
                _ => Some(child),
            };
            if let Some(target) = target {
                let target = self.dotted(target);
                self.add_ref(RefKind::Import, scope, target, node);
            }
        }
    }

    fn import_from(&mut self, node: Node, scope: Option<u32>) {
        let Some(module) = node.child_by_field_name("module_name") else {
            return;
        };
        let module_name = self.dotted(module);
        let prefix = if module_name.ends_with('.') {
            module_name.clone()
        } else {
            format!("{module_name}.")
        };
        if !module_name.chars().all(|c| c == '.') {
            self.add_ref(RefKind::Import, scope, module_name, node);
        }
        let mut cursor = node.walk();
        for child in node.children_by_field_name("name", &mut cursor) {
            let name = match child.kind() {
                "aliased_import" => child.child_by_field_name("name"),
                _ => Some(child),
            };
            if let Some(name) = name {
                let target = format!("{prefix}{}", self.dotted(name));
                self.add_ref(RefKind::Import, scope, target, node);
            }
        }
    }
}
