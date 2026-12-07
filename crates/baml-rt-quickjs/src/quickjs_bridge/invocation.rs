// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! Invocation JS code generation.
//!
//! Helpers that build the JS strings for __baml_stream, __js_tools[name], and
//! globalThis[function_name] invocations. Registration of natives lives in
//! baml_registration; this module only generates the call-site code.
//!
//! Every entrypoint is called as `func(args, host)`. The eval wrapper binds the invocation
//! it entered as `host` (and its handle as `__inv`); code evaluated without a scope has
//! neither, and its entrypoint receives no invocation object.

/// JS expression for the invocation object of the enclosing scoped eval.
const INVOCATION_EXPR: &str = "(typeof host === 'object' ? host : undefined)";

/// Build IIFE that gets globalThis.__js_tools[name], calls it with args, and __awaitAndStringify.
pub(crate) fn build_js_tool_invoke_js_code(tool_name: &str, args_json: &str) -> String {
    format!(
        r#"
        (function() {{
            try {{
                const args = {};
                const func = globalThis.__js_tools && globalThis.__js_tools["{}"];
                if (func === undefined || typeof func !== 'function') {{
                    return JSON.stringify({{ error: "JS tool not found" }});
                }}
                return __awaitAndStringify(func(args, {}));
            }} catch (error) {{
                return JSON.stringify({{ error: error.message || String(error) }});
            }}
        }})()
        "#,
        args_json, tool_name, INVOCATION_EXPR
    )
}

/// Build IIFE that calls the global entrypoint `function_name`, or the BAML function of that
/// name on the invocation, with args, and __awaitAndStringify.
pub(crate) fn build_js_function_invoke_js_code(function_name: &str, args_json: &str) -> String {
    format!(
        r#"
        (function() {{
            try {{
                const args = {};
                const invocation = {};
                const baml = invocation ? invocation.baml : undefined;
                const name = "{}";
                // An agent entrypoint is a global; a BAML function lives on the invocation.
                const func = typeof globalThis[name] === 'function'
                    ? globalThis[name]
                    : (baml && typeof baml[name] === 'function' ? (input) => baml[name](input) : undefined);
                if (func === undefined) {{
                    return JSON.stringify({{ error: "JS function not found: {}" }});
                }}
                return __awaitAndStringify(func(args, invocation));
            }} catch (error) {{
                return JSON.stringify({{ error: error.message || String(error) }});
            }}
        }})()
        "#,
        args_json, INVOCATION_EXPR, function_name, function_name
    )
}

/// Build IIFE for optional JS function: returns __absent when not found, else __awaitAndStringify.
pub(crate) fn build_optional_js_function_invoke_js_code(
    function_name: &str,
    args_json: &str,
) -> String {
    format!(
        r#"
        (function() {{
            try {{
                const args = {};
                const func = globalThis["{}"];
                if (func === undefined || typeof func !== 'function') {{
                    return JSON.stringify({{ __absent: true }});
                }}
                return __awaitAndStringify(func(args, {}));
            }} catch (error) {{
                return JSON.stringify({{ error: error.message || String(error) }});
            }}
        }})()
        "#,
        args_json, function_name, INVOCATION_EXPR
    )
}

/// Build IIFE for stream: tries globalThis["{}Stream"] then
/// __baml_stream(invocation, function_name, args).
pub(crate) fn build_stream_invoke_js_code(function_name: &str, args_json: &str) -> String {
    let stream_function = format!("{}Stream", function_name);
    format!(
        r#"
        (function() {{
            try {{
                const args = {};
                let promise;
                const streamFunc = globalThis["{}"];
                if (streamFunc !== undefined && typeof streamFunc === 'function') {{
                    promise = streamFunc(args, {});
                }} else {{
                    promise = __baml_stream(typeof __inv === 'string' ? __inv : "", "{}", JSON.stringify(args));
                }}
                return __awaitAndStringify(promise);
            }} catch (error) {{
                return JSON.stringify({{ error: error.message || String(error) }});
            }}
        }})()
        "#,
        args_json, stream_function, INVOCATION_EXPR, function_name
    )
}
