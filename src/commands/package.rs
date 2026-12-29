//! Narrow, non-executing parser for fixture policy comparisons. It does not
//! replace the shell hook or the launcher's tool-specific argument handling.

#[derive(Debug, PartialEq)]
pub(crate) enum Invocation<'a> {
    Script(&'a str, &'a [String]),
    Exec(&'a [String]),
    Other,
    Unknown,
}

fn simple_selector(s: &str) -> bool {
    let plain = |word: &str| {
        word.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && !word.contains("..")
            && word
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-:".contains(&c))
    };
    if let Some(scoped) = s.strip_prefix('@') {
        scoped
            .split_once('/')
            .is_some_and(|(scope, name)| plain(scope) && plain(name))
    } else {
        plain(s)
    }
}

pub(crate) fn locate<'a>(
    manager: &str,
    args: &'a [String],
    declared: impl Fn(&str) -> bool,
) -> Invocation<'a> {
    use Invocation::*;
    if manager != "pnpm" {
        return Unknown;
    }
    // Consume at most one literal selector. Repeated filters, directory
    // options and selectors with expressions remain outside this trial.
    let tail = match args {
        [option, value, rest @ ..]
            if matches!(option.as_str(), "--filter" | "-F") && simple_selector(value) =>
        {
            rest
        }
        _ => args,
    };
    let Some((command, rest)) = tail.split_first() else {
        return Unknown;
    };
    match command.as_str() {
        "exec" => {
            let tool = match rest {
                [dash, args @ ..] if dash == "--" => args,
                _ => rest,
            };
            match tool.first() {
                Some(name) if !name.is_empty() && !name.starts_with('-') => Exec(tool),
                _ => Unknown,
            }
        }
        "run" => match rest {
            [script, extra @ ..] if !script.is_empty() && !script.starts_with('-') => {
                Script(script, extra)
            }
            _ => Unknown,
        },
        "list" if rest.is_empty() => Other,
        // A direct invocation must be a declared script. Limit shorthand
        // to namespaced names to avoid treating pnpm built-ins as scripts.
        name if name.contains(':') && declared(name) => Script(name, rest),
        _ => Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_positions_distinguish_scripts_from_data() {
        let known = |name: &str| matches!(name, "test:quota" | "verify:quota");
        for (line, expected) in [
            ("run verify:quota", "verify:quota"),
            ("--filter web test:quota", "test:quota"),
            ("-F @example/web test:quota", "test:quota"),
            ("--filter group run test:quota", "test:quota"),
        ] {
            let args: Vec<_> = line.split_whitespace().map(String::from).collect();
            assert_eq!(
                locate("pnpm", &args, known),
                Invocation::Script(expected, &[])
            );
        }
        let filtered = ["--filter", "test:quota", "list"].map(String::from);
        assert_eq!(locate("pnpm", &filtered, known), Invocation::Other);
        let extra = ["run", "test:quota", "--", "--config", "custom.ts"].map(String::from);
        assert_eq!(
            locate("pnpm", &extra, known),
            Invocation::Script("test:quota", &extra[2..])
        );
        let exec = ["exec", "--", "vitest", "run"].map(String::from);
        assert_eq!(locate("pnpm", &exec, known), Invocation::Exec(&exec[2..]));
        assert_eq!(locate("npm", &extra, known), Invocation::Unknown);
    }

    #[test]
    fn package_examples_retain_hook_exemptions_and_launcher_boundaries() {
        use crate::commands::{hook, limits};
        for (command, queued) in [
            ("pnpm --filter web test:quota", true),
            ("pnpm run verify:quota", true),
            ("pnpm --filter test:quota list", false),
            ("/usr/bin/true test:quota", false),
            ("pnpm run test:watch", false),
            ("pnpm exec -- vitest run", true),
            ("devq -- pnpm run test:quota", false),
            ("devq -- pnpm run test:quota && pnpm run verify:quota", true),
        ] {
            assert_eq!(hook::needs_queue(command), queued, "{command}");
        }
        let words = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let args = words("pnpm -F web exec -- vitest run --max-workers=8 -- --max-workers=9");
        assert_eq!(
            locate("pnpm", &args[1..], |_| false),
            Invocation::Exec(&args[5..])
        );
        assert_eq!(
            limits::cap_command(&args, 3, &Default::default()),
            words("pnpm -F web exec -- vitest run --maxWorkers=3 -- --max-workers=9")
        );
    }

    #[test]
    fn ambiguous_package_inputs_are_not_reinterpreted() {
        for line in [
            "",
            "--filter",
            "--filter web",
            "--filter ...web test:quota",
            "-F @example/* run test:quota",
            "--filter ./web test:quota",
            "-F pkg... run test:quota",
            "-F a,b test:quota",
            "exec --",
            "run",
            "run -C",
            "-C $repo run test:quota",
            "--unknown test:quota",
            "--filter web -F app test:quota",
            "install",
            "unlisted:script",
        ] {
            let args: Vec<_> = line.split_whitespace().map(String::from).collect();
            assert_eq!(
                locate("pnpm", &args, |name| name == "test:quota"),
                Invocation::Unknown,
                "{line}"
            );
        }
    }
}
