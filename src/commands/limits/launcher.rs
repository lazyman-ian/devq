//! Resolve a worker tool without rewriting the outer launchers. Some entry
//! points span two words, for example Node followed by a Jest script.
use crate::commands::{executable, first, mobile, node_entry, python_args, skip_assignments};

pub(super) struct Launch<'a> {
    pub name: &'a str,
    pub wrappers: &'a [String],
    pub command: &'a [String],
    pub args: &'a [String],
}

pub(super) fn resolve(argv: &[String]) -> Option<Launch<'_>> {
    let mut inner = argv;
    let (name, executable_words) = loop {
        let (program, args) = inner.split_first()?;
        let name = executable(program);
        match name {
            "env" => inner = skip_assignments(args),
            name if name.starts_with("python") => {
                let rest = python_args(args);
                if !matches!(rest, [flag, module, ..] if flag == "-m" && module == "pytest") {
                    return None;
                }
                inner = &rest[1..];
            }
            "pnpm" | "npm" | "yarn" | "bun" => {
                let index = args.iter().position(|s| s == "exec")?;
                inner = &args[index + 1..];
                if first(inner) == "--" {
                    inner = &inner[1..];
                }
            }
            "npx" => {
                inner = args;
                while matches!(first(inner), "--yes" | "-y") {
                    inner = &inner[1..];
                }
            }
            "xcrun" if first(mobile::xcrun_tool(args)) == "xcodebuild" => {
                inner = mobile::xcrun_tool(args);
            }
            "node" => match node_entry(first(args)) {
                "vitest" => break ("vitest", 2),
                "jest" | "jest-cli" => break ("jest", 2),
                _ => break (name, 1),
            },
            _ => break (name, 1),
        }
    };
    Some(Launch {
        name,
        wrappers: &argv[..argv.len() - inner.len()],
        command: inner,
        args: &inner[executable_words..],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_boundaries_survive_nested_and_script_launchers() {
        let words = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        for (outer, tool, name, args) in [
            (
                "env CI=1 pnpm -C pkg exec -- npx -y",
                "node node_modules/vitest/vitest.mjs",
                "vitest",
                "run --reporter dot",
            ),
            (
                "npm exec",
                "node node_modules/jest-cli/bin/jest.js",
                "jest",
                "-w 1",
            ),
            ("python3 -B -m", "pytest", "pytest", "test_local.py -n5"),
            ("xcrun --sdk iphoneos", "xcodebuild", "xcodebuild", "build"),
            ("", "node", "node", "--test"),
            ("", "jest@30", "jest", ""),
        ] {
            let argv = words(&format!("{outer} {tool} {args}"));
            let launch = resolve(&argv).unwrap();
            assert_eq!(launch.name, name);
            assert_eq!(launch.wrappers, words(outer));
            assert_eq!(launch.command, words(&format!("{tool} {args}")));
            assert_eq!(launch.args, words(args));
        }
        for opaque in [
            "",
            "env FOO=1",
            "pnpm run lint",
            "npm exec --",
            "python3 -m unittest",
        ] {
            assert!(resolve(&words(opaque)).is_none(), "{opaque}");
        }
    }
}
