//! Generated projects with many similar names and realistic distractors.
//! The grader reads the final tree without executing generated code.
use super::{Files, Task};

pub(super) fn tasks() -> Vec<Task> {
    let parser = (0..320)
        .map(|i| format!("def parse_{i}(value):\n    return value + {i}\n\n"))
        .collect::<String>();
    let migrator = (0..120)
        .map(|i| format!("pub fn upgrade_{i}() -> u32 {{ {i} }}\n"))
        .collect::<String>();
    let settings = (1..=1200)
        .map(|i| format!("worker_{i} = passive\n"))
        .collect::<String>();
    vec![
        Task {
            id:"symbol-fix".into(),
            prompt:"In src/parser.py, change only the plus in parse_218 to a minus. Leave neighboring functions untouched.".into(),
            before:Files::from([("src/parser.py".into(),parser.clone())]),
            after:Files::from([("src/parser.py".into(),parser.replace("value + 218","value - 218"))]),
        },
        Task {
            id:"move-api".into(),
            prompt:"Rename the Rust function upgrade_11 to migrate_11 in its definition and all Rust callers, preserving the legacy name in strings and comments.".into(),
            before:Files::from([
                ("src/api.rs".into(),migrator.clone()),
                ("src/main.rs".into(),"fn main() { println!(\"upgrade_11 {}\", api::upgrade_11()); }\n".into()),
                ("tests/api.rs".into(),"// formerly upgrade_11\nuse api::upgrade_11;\n#[test] fn current() { assert_eq!(upgrade_11(), 11); }\n".into()),
                ("old.md".into(),"upgrade_11\n".into()),
            ]),
            after:Files::from([
                ("src/api.rs".into(),migrator.replace("upgrade_11()", "migrate_11()")),
                ("src/main.rs".into(),"fn main() { println!(\"upgrade_11 {}\", api::migrate_11()); }\n".into()),
                ("tests/api.rs".into(),"// formerly upgrade_11\nuse api::migrate_11;\n#[test] fn current() { assert_eq!(migrate_11(), 11); }\n".into()),
            ]),
        },
        Task {
            id:"test-diagnostic".into(),
            prompt:"Use the failure report and test to fix the off-by-one in the implementation. Change just the comparison operator. Leave the test and report unchanged.".into(),
            before:Files::from([
                ("build/failures.txt".into(),"tests/limits.py:3: AssertionError: boundary is rejected at 20\n".into()),
                ("tests/limits.py".into(),"from app.limits import allowed\n\ndef test_boundary(): assert allowed(20)\n".into()),
                ("app/limits.py".into(),"def allowed(age):\n    return age > 20\n".into()),
                ("app/archive.py".into(),"def allowed(age):\n    return age > 20\n".into()),
            ]),
            after:Files::from([("app/limits.py".into(),"def allowed(age):\n    return age >= 20\n".into())]),
        },
        Task {
            id:"distant-workers".into(),
            prompt:"Read the deployment list in deploy.txt. In cluster.ini, replace passive with active only for the listed worker IDs.".into(),
            before:Files::from([
                ("deploy.txt".into(),"31\n608\n1197\n".into()),
                ("cluster.ini".into(),settings.clone()),
            ]),
            after:Files::from([("cluster.ini".into(),[31,608,1197].iter().fold(settings,|s,id|s.replace(&format!("worker_{id} = passive"),&format!("worker_{id} = active"))))]),
        }
    ]
}
