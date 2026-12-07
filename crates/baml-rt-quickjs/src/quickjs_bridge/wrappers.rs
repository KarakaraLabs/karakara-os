// SPDX-FileCopyrightText: 2026 Semiotic AI, Inc.
//
// SPDX-License-Identifier: Apache-2.0

//! JS side of the per-invocation host surface.
//!
//! Agent code never calls a scope-resolving native directly. The host builds one
//! invocation object per invocation with `__host_invocation(handle)` and passes it to the
//! JS entrypoint; its methods close over the handle and hand it to the natives.

/// Installs `globalThis.__host_invocation(handle)`.
///
/// The returned object carries the host calls that belong to one invocation: tool
/// sessions, one-shot tools, BAML functions (`baml.<Name>` and `baml.<Name>Stream`) and the
/// stream yield sink. BAML function names are read from `globalThis.__baml_function_names`
/// when the object is built, so functions registered later are picked up.
pub(crate) const HOST_INVOCATION_FACTORY_JS: &str = r#"(function() {
    function toArgObject(args) {
        const argObj = {};
        if (args.length === 1 && typeof args[0] === 'object') {
            Object.assign(argObj, args[0]);
        } else {
            args.forEach((arg, idx) => {
                argObj[`arg${idx}`] = arg;
            });
        }
        return argObj;
    }

    globalThis.__baml_function_names = globalThis.__baml_function_names || [];

    globalThis.__host_invocation = function(inv) {
        const ctx = { __inv: inv, baml: {} };

        for (const name of globalThis.__baml_function_names) {
            ctx.baml[name] = async function(...args) {
                return await __baml_invoke(inv, name, JSON.stringify(toArgObject(args)));
            };
            ctx.baml[name + "Stream"] = async function(...args) {
                return await __baml_stream(inv, name, JSON.stringify(toArgObject(args)));
            };
        }

        ctx.yield = function(chunk) {
            __baml_chat_yield_host(inv, JSON.stringify(chunk));
        };

        ctx.openToolSession = async function(toolName, openInput) {
            const sessionId = await __tool_session_open(inv, toolName, JSON.stringify(openInput ?? {}));
            let phase = "Open";
            const isTerminal = () => phase === "Finish" || phase === "Abort";
            const assertNotTerminal = (op) => {
                if (isTerminal()) {
                    throw new Error(`Tool session ${sessionId} cannot ${op} after terminal phase ${phase}`);
                }
            };
            return {
                sessionId,
                phase: function() {
                    return phase;
                },
                send: async function(args) {
                    assertNotTerminal("send");
                    const argObj = args ?? {};
                    const out = await __tool_session_send(inv, sessionId, JSON.stringify(argObj));
                    phase = "Send";
                    return out;
                },
                continue: async function(readInput) {
                    assertNotTerminal("continue");
                    const out = await __tool_session_read(inv, sessionId, JSON.stringify(readInput ?? {}));
                    phase = "Continue";
                    return out;
                },
                finish: async function() {
                    assertNotTerminal("finish");
                    const out = await __tool_session_finish(inv, sessionId);
                    phase = "Finish";
                    return out;
                },
                abort: async function(reason) {
                    assertNotTerminal("abort");
                    const out = await __tool_session_abort(inv, sessionId, reason);
                    phase = "Abort";
                    return out;
                }
            };
        };

        // Guest JS tools run directly with this invocation; host one-shot tools go through
        // __tool_invoke_one_shot, which enforces the manifest allowlist and OneShot
        // capability before driving the session.
        ctx.invokeTool = async function(toolName, args) {
            const jsTools = globalThis.__js_tools || {};
            if (typeof jsTools[toolName] === 'function') {
                const argsObj = typeof args === 'object' && args !== null ? args : { value: args };
                return await jsTools[toolName](argsObj, ctx);
            }
            return await __tool_invoke_one_shot(inv, toolName, JSON.stringify(args));
        };

        return ctx;
    };
})()"#;

/// Script that makes `function_names` available as `baml.<Name>` on invocation objects.
pub(crate) fn build_baml_function_names_script(function_names: &[String]) -> String {
    let names = serde_json::to_string(function_names)
        .expect("a list of function names always serializes to JSON");
    format!(
        r#"(function() {{
            const known = globalThis.__baml_function_names || [];
            for (const name of {names}) {{
                if (known.indexOf(name) < 0) known.push(name);
            }}
            globalThis.__baml_function_names = known;
        }})()"#
    )
}
