# OpenIdea-MybatisX
MyBatisX plugin adapted for OpenIDEA (Rust/WebAssembly). The local IntelliJ MyBatisX 1.8.0
plugin is the behavior baseline; OpenIDEA interactions may differ.

## Mapper XML class-name navigation

Put the caret on a Java class name in `resultMap type`, statement `resultType`/`parameterType`,
`collection ofType`, or `javaType`, then invoke Go to Definition. It searches project Java
symbols and matching source filenames, validates package names for fully qualified types, and
returns the class declaration location. Simple names may produce multiple targets; missing
classes return no target.

Verified in OpenIDEA: `resultType` in `AreaMapper.xml` jumps to `ProvincePo.java`.

## Other features

- Mapper interface ↔ XML navigation, gutter line markers, and statement-id jumps.
- `#{param}` in XML jumps to the Java parameter or entity field; `column=` jumps to the
  entity field.
- Completion for XML tags, class names, parameter names, and entity fields.
- Inspections for missing namespace, unmatched statement ids, and unresolvable parameters.
- Quick fixes: generate SQL for `@Select`-style annotations, generate `@Param` annotations.
- Commands: Mapper tree view, statement/Mapper XML/@Param/CRUD/database code generation,
  SQL formatting, and a Search Everywhere category.

## Build

```sh
cargo test                  # unit tests
openidea-plugin build .     # wasm32-wasip2 build to dist/
openidea-plugin link .      # load into OpenIDEA for development
```

## Known gaps

- No persistent constant-time class index; definitions resolve at query time.
- Smart JPA generation is limited to method-name parsing, not the full upstream dialog.
- `Maven`/`Gradle` integration and live template files are not implemented.
