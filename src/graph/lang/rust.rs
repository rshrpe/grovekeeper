//! Rust facts: modules, types, traits, functions, methods, `use` paths, trait impls and calls.

use super::{Builder, Visitor};
use crate::graph::facts::{FileFacts, RefKind, SymbolKind};
use crate::graph::lang::Lang;
use tree_sitter::{Node, Tree};

struct Walker<'a> {
    b: Builder<'a>,
    /// Impl blocks: owner type name, enclosing module, method symbols, trait ref index.
    impls: Vec<Impl>,
}

struct Impl {
    type_name: String,
    scope: Option<u32>,
    methods: Vec<u32>,
    inherit: Option<usize>,
}

pub fn extract(tree: &Tree, source: &[u8]) -> FileFacts {
    let mut walker = Walker {
        b: Builder::new(Lang::Rust, source),
        impls: Vec::new(),
    };
    walker.visit(tree.root_node(), None, 0);
    walker.attach_impls();
    walker.b.facts
}

impl Visitor for Walker<'_> {
    fn visit(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        if !self.b.enter(depth) {
            return;
        }
        match node.kind() {
            "mod_item" => return self.definition(node, scope, depth, SymbolKind::Module),
            "struct_item" | "union_item" => {
                return self.definition(node, scope, depth, SymbolKind::Struct);
            }
            "enum_item" => return self.definition(node, scope, depth, SymbolKind::Enum),
            "trait_item" => return self.definition(node, scope, depth, SymbolKind::Trait),
            "function_item" | "function_signature_item" => {
                let kind = if self.b.kind_of(scope) == Some(SymbolKind::Trait) {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                return self.definition(node, scope, depth, kind);
            }
            "const_item" | "static_item" => {
                return self.definition(node, scope, depth, SymbolKind::Constant);
            }
            "impl_item" => return self.implementation(node, scope, depth),
            "use_declaration" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    let mut paths = Vec::new();
                    self.use_paths(argument, "", &mut paths);
                    for path in paths {
                        self.b.add_ref(RefKind::Import, scope, path, node);
                    }
                }
                return;
            }
            "call_expression" => {
                if let Some(function) = node.child_by_field_name("function") {
                    let target = self.callee(function);
                    self.b.add_ref(RefKind::Call, scope, target, node);
                }
            }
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
        let id = self.b.add_symbol(node, name, kind, scope, "::");
        self.members(node, id, depth);
    }

    /// Scan parameters, body and defaults of a definition with `id` as the enclosing symbol.
    fn members(&mut self, node: Node, id: u32, depth: usize) {
        for field in ["parameters", "value", "body"] {
            if let Some(child) = node.child_by_field_name(field) {
                self.visit(child, Some(id), depth + 1);
            }
        }
    }

    /// `impl Type { … }` and `impl Trait for Type { … }`: methods are `Type::method`, and the
    /// trait is inherited by the type when it is declared in this file.
    fn implementation(&mut self, node: Node, scope: Option<u32>, depth: usize) {
        let Some(ty) = node.child_by_field_name("type") else {
            return self.children(node, scope, depth);
        };
        let type_name = self.type_name(ty);
        let mut inherit = None;
        if let Some(tr) = node.child_by_field_name("trait") {
            let target = self.type_name(tr);
            inherit = Some(self.b.facts.refs.len());
            self.b.add_ref(RefKind::Inherit, None, target, tr);
        }
        let mut methods = Vec::new();
        let Some(body) = node.child_by_field_name("body") else {
            return;
        };
        let mut cursor = body.walk();
        for item in body.named_children(&mut cursor) {
            if item.kind() == "function_item"
                && let Some(name) = item.child_by_field_name("name")
            {
                let name = self.b.text(name);
                let qualified = match scope {
                    Some(s) => format!(
                        "{}::{type_name}::{name}",
                        self.b.facts.symbols[s as usize].qualified
                    ),
                    None => format!("{type_name}::{name}"),
                };
                let id = self
                    .b
                    .add_qualified(item, name, qualified, SymbolKind::Method, scope);
                methods.push(id);
                self.members(item, id, depth + 1);
            } else if !matches!(item.kind(), "const_item" | "static_item") {
                self.visit(item, scope, depth + 2);
            }
        }
        self.impls.push(Impl {
            type_name,
            scope,
            methods,
            inherit,
        });
    }

    /// Methods (and the trait they implement) belong to the type declared in this file, if any.
    fn attach_impls(&mut self) {
        for imp in std::mem::take(&mut self.impls) {
            let owner = self
                .b
                .facts
                .symbols
                .iter()
                .position(|s| {
                    s.parent == imp.scope
                        && imp.type_name.rsplit("::").next() == Some(s.name.as_str())
                        && matches!(
                            s.kind,
                            SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Trait
                        )
                })
                .map(|i| i as u32);
            let Some(owner) = owner else { continue };
            for method in imp.methods {
                self.b.facts.symbols[method as usize].parent = Some(owner);
            }
            if let Some(index) = imp.inherit {
                self.b.facts.refs[index].from = Some(owner);
            }
        }
    }

    /// A type's own name, without generic arguments.
    fn type_name(&self, node: Node) -> String {
        match node.kind() {
            "generic_type" => node
                .child_by_field_name("type")
                .map_or_else(String::new, |inner| self.type_name(inner)),
            _ => self.b.squeezed(node),
        }
    }

    /// The path a call goes to; method calls give `receiver.method` when the receiver is a name.
    fn callee(&self, function: Node) -> String {
        match function.kind() {
            "identifier" | "scoped_identifier" => self.b.squeezed(function),
            "generic_function" => function
                .child_by_field_name("function")
                .map_or_else(String::new, |inner| self.callee(inner)),
            "field_expression" => {
                let field = function
                    .child_by_field_name("field")
                    .map(|f| self.b.text(f))
                    .unwrap_or_default();
                match function.child_by_field_name("value") {
                    Some(value) if matches!(value.kind(), "self" | "identifier") => {
                        format!("{}.{field}", self.b.text(value))
                    }
                    _ => field,
                }
            }
            _ => String::new(),
        }
    }

    /// Every full path a `use` argument brings in (`a::{b, c::d}` gives `a::b`, `a::c::d`).
    fn use_paths(&self, node: Node, prefix: &str, out: &mut Vec<String>) {
        let join = |name: &str| {
            if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}::{name}")
            }
        };
        match node.kind() {
            "scoped_use_list" => {
                let base = node
                    .child_by_field_name("path")
                    .map_or_else(String::new, |p| join(&self.b.squeezed(p)));
                if let Some(list) = node.child_by_field_name("list") {
                    let mut cursor = list.walk();
                    for item in list.named_children(&mut cursor) {
                        self.use_paths(item, &base, out);
                    }
                }
            }
            "use_list" => {
                let mut cursor = node.walk();
                for item in node.named_children(&mut cursor) {
                    self.use_paths(item, prefix, out);
                }
            }
            "use_as_clause" => {
                if let Some(path) = node.child_by_field_name("path") {
                    self.use_paths(path, prefix, out);
                }
            }
            "use_wildcard" => {
                let mut cursor = node.walk();
                if let Some(path) = node.named_children(&mut cursor).next() {
                    out.push(join(&self.b.squeezed(path)));
                } else if !prefix.is_empty() {
                    out.push(prefix.to_string());
                }
            }
            // `self` inside a list stands for the prefix itself.
            "self" if !prefix.is_empty() => out.push(prefix.to_string()),
            "identifier" | "scoped_identifier" | "crate" | "super" | "self" => {
                out.push(join(&self.b.squeezed(node)));
            }
            _ => {}
        }
    }
}
