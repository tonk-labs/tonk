"""What check-old-notation.py finds, and what it leaves alone."""

import importlib.util
import unittest
from pathlib import Path

PATH = Path(__file__).resolve().parent.parent / "check-old-notation.py"
SPEC = importlib.util.spec_from_file_location("check_old_notation", PATH)
CHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK)


def lines(path, text):
    return sorted({line for line, _, _ in CHECK.old_forms(path, text)})


class OldForms(unittest.TestCase):
    def test_finds_text_put_together_by_hand(self):
        self.assertEqual(lines("a.rs", 'fn f() {\n    format!("{head}!:\\n  this: {this}\\n")\n}'), [2])
        self.assertEqual(lines("a.rs", 'format!("{}!: {}", head, name)'), [1])
        self.assertEqual(lines("a.rs", 'let a = r#"\nconcept!: &todo\n  with:\n"#;'), [2])
        self.assertEqual(lines("a.rs", "/// A row reads\n/// todo!:\n///   this: id:a\n"), [2, 3])
        self.assertEqual(lines("a.mjs", "run(`todo!:\n  this: ${id}\n`)"), [1, 2])
        self.assertEqual(lines("a.js", "run('todo!:\\n  title: x')"), [1])
        self.assertEqual(lines("a.sh", 'printf "note!: &a\\n" | tonk eval -'), [1])

    def test_finds_it_in_pages_and_templates(self):
        page = "# Rules\n\n```dialog-yaml\nrule!:\n  when:\n    - assert: todo\n```\n"
        self.assertEqual(lines("a.md", page), [3, 4, 6])
        self.assertEqual(lines("a.clj", '(todo:1 :note/text "todo!:\n  this: id:a")'), [1, 2])
        self.assertEqual(lines("a.html", "<pre>todo!:\n  title: x</pre>"), [1])

    def test_leaves_the_code_around_it_alone(self):
        for path, text in [
            ("a.rs", "struct Row {\n    this: Entity,\n}\nlet row = Row { this: id, a: &b };"),
            ("a.rs", "macro_rules! todo { () => {} }\nassert!(a);"),
            ("a.ts", "class A {\n  name!: string;\n  this: number\n}"),
            ("a.js", "check({ assert: value, this: 1 })"),
            ("a.swift", 'let text = """\n  }}, terms: {this: subject, a: 1}\n"""'),
            ("a.html", "<script>\n  ask({\n    this: route.site,\n  })\n</script>"),
            ("a.css", "a { color: red !important }"),
            ("a.yml", "anchors:\n  a: &a\n    b: c\n  uses: actions/checkout@v4"),
        ]:
            self.assertEqual(CHECK.old_forms(path, text), [], text)

    def test_leaves_the_notation_of_today_alone(self):
        text = """(concept :todo/title @description "What to do." :the app.todo/title :as text)
(assert (todo:1 :todo/title "Milk"))
(:todo/add! {:title "Eggs"})
(rule (_ :todo/add! {:title ?title}) (assert (?this :todo/title ?title)))"""
        self.assertEqual(CHECK.old_forms("a.clj", text), [])
        self.assertEqual(CHECK.old_forms("a.md", f"```dialog\n{text}\n```\n"), [])


if __name__ == "__main__":
    unittest.main()
