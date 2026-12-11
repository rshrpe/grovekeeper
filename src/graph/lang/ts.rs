//! TypeScript, TSX and JavaScript facts: functions, classes, methods, exported constants,
//! interfaces, type aliases, enums, namespaces, imports, `extends`/`implements`, calls and JSX elements.

use super::{Builder, Visitor};
use crate::graph::facts::{FileFacts, RefKind, SymbolKind};
use crate::graph::lang::Lang;
use tree_sitter::{Node, Tree};

struct Walker<'a> {
    b: Builder<'a>,
}

pub fn extract(lang: Lang, tree: &Tree, source: &[u8]) -> FileFacts {
    let mut walker = Walker {
        b: Builder::new(lang, source),
    };
    walker.visit(tree.root_node(), None, 0);
    walker.b.facts
}

fn is_function_value(node: Node) -> bool {
    matches!(
        node.kind(),
        "arrow_function" | "function_expression" | "function" | "generator_function"
    )
}

impl Visitor for Walker<'_> {
    fn visit(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        if !self.b.enter(depth) {
            return;
        }
        match node.kind() {
            "function_declaration" | "generator_function_declaration" => {
                return self.definition(node, scope, depth, SymbolKind::Function);
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                return self.class(node, scope, depth);
            }
            "interface_declaration" => return self.interface(node, scope, depth),
            "type_alias_declaration" => {
                return self.definition(node, scope, depth, SymbolKind::Interface);
            }
            "enum_declaration" => return self.definition(node, scope, depth, SymbolKind::Enum),
            "internal_module" | "module" => {
                return self.definition(node, scope, depth, SymbolKind::Module);
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                return self.definition(node, scope, depth, SymbolKind::Method);
            }
            "public_field_definition" | "field_definition" => {
                return self.field(node, scope, depth);
            }
            "variable_declarator" => return self.declarator(node, scope, depth),
            "import_statement" => {
                self.module_source(node, scope);
                return;
            }
            "export_statement" => self.module_source(node, scope),
            "call_expression" => self.call(node, scope),
            "jsx_opening_element" | "jsx_self_closing_element" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let target = self.b.squeezed(name);
                    let component = target
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_uppercase() || c == '_' || c == '$')
                        || target.contains('.');
                    if component {
                        self.b.add_ref(RefKind::Call, scope, target, node);
                    }
                }
            }
            _ => {}
        }
        self.children(node, scope, depth);
    }
}

impl Walker<'_> {
    /// A named definition; its parameters and body are scanned with it as the enclosing symbol.
    fn definition(&mut self, node: Node, scope: Option<u32>, depth: usize, kind: SymbolKind) {
        let Some(name) = node.child_by_field_name("name") else {
            return self.children(node, scope, depth);
        };
        let name = self.symbol_name(name);
        let id = self.b.add_symbol(node, name, kind, scope, ".");
        self.members(node, id, depth);
    }

    fn members(&mut self, node: Node, id: u32, depth: usize) {
        for field in ["parameters", "value", "body"] {
            if let Some(child) = node.child_by_field_name(field) {
                self.visit(child, Some(id), depth + 1);
            }
        }
    }

    fn symbol_name(&self, name: Node) -> String {
        let text = self.b.text(name);
        text.trim_matches(['"', '\'', '`']).to_string()
    }

    fn class(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let Some(name) = node.child_by_field_name("name") else {
            // An anonymous class expression: its body belongs to the enclosing symbol.
            return self.children(node, scope, depth);
        };
        let name = self.b.text(name);
        let id = self.b.add_symbol(node, name, SymbolKind::Class, scope, ".");
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "class_heritage" {
                self.heritage(child, id);
            }
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.visit(body, Some(id), depth + 1);
        }
    }

    fn interface(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let Some(name) = node.child_by_field_name("name") else {
            return self.children(node, scope, depth);
        };
        let name = self.b.text(name);
        let id = self
            .b
            .add_symbol(node, name, SymbolKind::Interface, scope, ".");
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "extends_type_clause" {
                self.inherit_all(child, id);
            }
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.visit(body, Some(id), depth + 1);
        }
    }

    /// `extends` and `implements` of a class: TypeScript wraps them in clauses, JavaScript does not.
    fn heritage(&mut self, heritage: Node, class: u32) {
        let mut cursor = heritage.walk();
        for clause in heritage.named_children(&mut cursor) {
            match clause.kind() {
                "extends_clause" | "implements_clause" => self.inherit_all(clause, class),
                _ => self.inherit(clause, class),
            }
        }
    }

    fn inherit_all(&mut self, clause: Node, owner: u32) {
        let mut cursor = clause.walk();
        for item in clause.named_children(&mut cursor) {
            self.inherit(item, owner);
        }
    }

    fn inherit(&mut self, node: Node, owner: u32) {
        let target = self.type_name(node);
        self.b.add_ref(RefKind::Inherit, Some(owner), target, node);
    }

    /// A type or expression used as a base: its own name without type arguments.
    fn type_name(&self, node: Node) -> String {
        match node.kind() {
            "generic_type" => node
                .child_by_field_name("name")
                .map_or_else(String::new, |n| self.b.squeezed(n)),
            "call_expression" => node
                .child_by_field_name("function")
                .map_or_else(String::new, |n| self.b.squeezed(n)),
            "identifier" | "type_identifier" | "member_expression" | "nested_type_identifier" => {
                self.b.squeezed(node)
            }
            _ => String::new(),
        }
    }

    /// `x = () => …` as a class member is a method; other fields are only scanned.
    fn field(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let function = node
            .child_by_field_name("value")
            .filter(|v| is_function_value(*v));
        match (node.child_by_field_name("name"), function) {
            (Some(name), Some(_)) => {
                let name = self.symbol_name(name);
                let id = self
                    .b
                    .add_symbol(node, name, SymbolKind::Method, scope, ".");
                self.members(node, id, depth);
            }
            _ => self.children(node, scope, depth),
        }
    }

    /// `const f = () => …` is a function anywhere; any other `export const` is a constant.
    fn declarator(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let name = node
            .child_by_field_name("name")
            .filter(|n| n.kind() == "identifier");
        let value = node.child_by_field_name("value");
        let kind = match value {
            Some(v) if is_function_value(v) => Some(SymbolKind::Function),
            _ if self.exported(node) => Some(SymbolKind::Constant),
            _ => None,
        };
        match (name, kind) {
            (Some(name), Some(kind)) => {
                let name = self.b.text(name);
                let id = self.b.add_symbol(node, name, kind, scope, ".");
                if let Some(value) = value {
                    self.visit(value, Some(id), depth + 1);
                }
            }
            _ => self.children(node, scope, depth),
        }
    }

    fn exported(&self, declarator: Node) -> bool {
        declarator
            .parent()
            .and_then(|declaration| declaration.parent())
            .is_some_and(|statement| statement.kind() == "export_statement")
    }

    /// The `'…'` specifier of an import or re-export, verbatim without its quotes.
    fn module_source(&mut self, node: Node, scope: Option<u32>) {
        let mut source = node.child_by_field_name("source");
        if source.is_none() {
            // `import x = require('old')`: the specifier is inside the require clause.
            let mut cursor = node.walk();
            source = node
                .named_children(&mut cursor)
                .find(|c| c.kind() == "import_require_clause")
                .and_then(|clause| clause.child_by_field_name("source"));
        }
        if let Some(source) = source {
            let target = self.string_value(source);
            self.b.add_ref(RefKind::Import, scope, target, node);
        }
    }

    fn string_value(&self, node: Node) -> String {
        self.b.text(node).trim_matches(['"', '\'', '`']).to_string()
    }

    /// `require('x')` and `import('x')` are imports; other calls go to `callee`.
    fn call(&mut self, node: Node, scope: Option<u32>) {
        let Some(function) = node.child_by_field_name("function") else {
            return;
        };
        let specifier = || {
            let args = node.child_by_field_name("arguments")?;
            let first = args.named_child(0)?;
            matches!(first.kind(), "string" | "template_string")
                .then(|| self.string_value(first))
                .filter(|s| !s.contains("${"))
        };
        let is_import = function.kind() == "import"
            || (function.kind() == "identifier" && self.b.text(function) == "require");
        if is_import {
            if let Some(target) = specifier() {
                self.b.add_ref(RefKind::Import, scope, target, node);
            }
            return;
        }
        let target = self.callee(function);
        self.b.add_ref(RefKind::Call, scope, target, node);
    }

    /// The name a call goes to; `this.m()` and `object.m()` keep a plain receiver.
    fn callee(&self, function: Node) -> String {
        match function.kind() {
            "identifier" => self.b.text(function),
            "member_expression" => {
                let property = function
                    .child_by_field_name("property")
                    .map(|p| self.b.text(p))
                    .unwrap_or_default();
                match function.child_by_field_name("object") {
                    Some(object) if matches!(object.kind(), "this" | "identifier") => {
                        format!("{}.{property}", self.b.text(object))
                    }
                    _ => property,
                }
            }
            "parenthesized_expression" | "non_null_expression" | "as_expression" => function
                .named_child(0)
                .map_or_else(String::new, |inner| self.callee(inner)),
            _ => String::new(),
        }
    }
}
