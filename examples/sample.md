# Rex Markdown

A **fast** markdown viewer that renders with the *kitty graphics protocol*, with `inline code`, ~~strikethrough~~ and [links](https://example.com). Emoji work too 🚀.

## Lists

- First item with **bold** text
- Second item that is long enough to wrap onto another line so that we can see how the hanging indent behaves in practice
  - Nested item
    - Deeper
- [ ] An open task
- [x] A finished task

1. One
2. Two
3. Three

## Code

```rust
fn main() {
    println!("hello, {}", "world");
}
```

> A blockquote with *emphasis*, spanning a couple of lines so that the bar on the left is visible.

> [!WARNING]
> GitHub-style alerts get a coloured bar and title.

| Name | Kind | Size |
|------|:----:|-----:|
| doc.rs | parser | 9 KB |
| layout.rs | layout engine with a long description | 18 KB |

---

### Heading three
#### Heading four

Final paragraph with a footnote.[^1] See [the lists](#lists).

[^1]: The footnote text.

## A deliberately long heading that has to wrap onto a second line in a narrow pane

| Release | Downloads | Change |
|---------|----------:|-------:|
| 0.1.0 | 1,204 | +11.1% |
| 0.2.0 | 18,930 | +1471.9% |

This paragraph is written so that, at a typical width, its final line would otherwise hold only one word.
