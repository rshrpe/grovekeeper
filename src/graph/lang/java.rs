//! Java facts: types, methods, fields, imports, inheritance, calls and type uses.

use super::{Builder, Visitor};
use crate::graph::facts::{FileFacts, RefKind, SymbolKind};
use crate::graph::lang::Lang;
use tree_sitter::{Node, Tree};

struct Walker<'a> {
    b: Builder<'a>,
}

pub fn extract(tree: &Tree, source: &[u8]) -> FileFacts {
    let mut walker = Walker {
        b: Builder::new(Lang::Java, source),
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
            "package_declaration" => {
                if let Some(name) = first_name(node) {
                    self.b.prefix = self.b.squeezed(name);
                }
                return;
            }
            "import_declaration" => {
                if let Some(name) = first_name(node) {
                    let target = self.b.squeezed(name);
                    self.b.add_ref(RefKind::Import, scope, target, node);
                }
                return;
            }
            "class_declaration" | "record_declaration" => {
                return self.definition(node, scope, depth, SymbolKind::Class);
            }
            "interface_declaration" => {
                return self.definition(node, scope, depth, SymbolKind::Interface);
            }
            "enum_declaration" => return self.definition(node, scope, depth, SymbolKind::Enum),
            "method_declaration" | "constructor_declaration" => {
                return self.definition(node, scope, depth, SymbolKind::Method);
            }
            "field_declaration" => return self.field(node, scope, depth),
            "formal_parameter" | "spread_parameter" => {
                self.type_uses(node.child_by_field_name("type"), scope);
            }
            "method_invocation" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let target = match node.child_by_field_name("object") {
                        Some(object)
                            if matches!(
                                object.kind(),
                                "identifier" | "field_access" | "this" | "super"
                            ) =>
                        {
                            format!("{}.{}", self.b.squeezed(object), self.b.text(name))
                        }
                        _ => self.b.text(name),
                    };
                    self.b.add_ref(RefKind::Call, scope, target, node);
                }
            }
            "object_creation_expression" => {
                self.type_uses(node.child_by_field_name("type"), scope);
            }
            _ => {}
        }
        self.children(node, scope, depth);
    }
}

/// The name child of a package or import declaration.
fn first_name(node: Node) -> Option<Node> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|c| matches!(c.kind(), "identifier" | "scoped_identifier"))
}

impl Walker<'_> {
    fn definition(&mut self, node: Node, scope: Option<u32>, depth: usize, kind: SymbolKind) {
        let Some(name) = node.child_by_field_name("name") else {
            return self.children(node, scope, depth);
        };
        let name = self.b.text(name);
        let id = self.b.add_symbol(node, name, kind, scope, ".");
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                // `extends` of a class, `implements`, and `extends` of an interface.
                "superclass" | "super_interfaces" | "extends_interfaces" => {
                    self.inherits(child, id);
                }
                "formal_parameters" | "class_body" | "interface_body" | "enum_body"
                | "constructor_body" | "block" => {
                    self.children(child, Some(id), depth + 1);
                }
                _ => {}
            }
        }
    }

    fn inherits(&mut self, node: Node, from: u32) {
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            let mut cursor = current.walk();
            for child in current.named_children(&mut cursor) {
                match child.kind() {
                    "type_list" => stack.push(child),
                    _ => {
                        if let Some(base) = base_type(child) {
                            let target = self.b.squeezed(base);
                            self.b.add_ref(RefKind::Inherit, Some(from), target, base);
                        }
                    }
                }
            }
        }
    }

    /// One field symbol per declarator, each using the declared type.
    fn field(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let ty = node.child_by_field_name("type");
        let mut cursor = node.walk();
        for declarator in node.children_by_field_name("declarator", &mut cursor) {
            if let Some(name) = declarator.child_by_field_name("name") {
                let name = self.b.text(name);
                let id = self
                    .b
                    .add_symbol(declarator, name, SymbolKind::Field, scope, ".");
                self.type_uses(ty, Some(id));
                if let Some(value) = declarator.child_by_field_name("value") {
                    self.visit(value, Some(id), depth + 1);
                }
            }
        }
    }

    /// Type uses for every class-like name in a type, type arguments included.
    fn type_uses(&mut self, ty: Option<Node>, from: Option<u32>) {
        let Some(ty) = ty else { return };
        match ty.kind() {
            "type_identifier" | "scoped_type_identifier" => {
                let target = self.b.squeezed(ty);
                self.b.add_ref(RefKind::TypeUse, from, target, ty);
            }
            "void_type" | "integral_type" | "floating_point_type" | "boolean_type" => {}
            _ => {
                let mut cursor = ty.walk();
                for child in ty.named_children(&mut cursor) {
                    self.type_uses(Some(child), from);
                }
            }
        }
    }
}

/// The class name of a possibly generic type reference (`Base<T>` gives `Base`).
fn base_type(node: Node) -> Option<Node> {
    match node.kind() {
        "type_identifier" | "scoped_type_identifier" => Some(node),
        "generic_type" => {
            let mut cursor = node.walk();
            node.named_children(&mut cursor).find_map(base_type)
        }
        _ => None,
    }
}
