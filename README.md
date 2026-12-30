# xUtils

xUtils 是一个全 Rust 的桌面 JSON 工具。当前面向 Apple Silicon Mac，支持格式化、压缩、语法校验、折叠预览和 JSONPath 查询。JSON 在本机处理，输入和输出在关闭窗口后清除。

## 运行

需要 Rust 1.95 或更新的稳定工具链，以及 macOS 的 Xcode Command Line Tools。

```sh
xcode-select -p
rustc --version
cargo run --release --locked
```

Rust 可通过 [rustup](https://rustup.rs/) 安装。如果当前终端还找不到 Cargo，运行 `source "$HOME/.cargo/env"` 后重试。

左栏支持直接编辑、从剪贴板粘贴、载入示例和清空。清空后可以用 ⌘Z 撤销。右栏可选格式化或压缩，格式化支持 2 空格或 4 空格缩进。点击错误行列可以回到输入位置。复制按钮始终复制完整的 JSON，包括预览中已折叠或省略的内容。

拖动两栏之间的分隔线可调整宽度。左侧输入按栏宽自动换行，原文仍保留原有换行。macOS 界面使用系统字体 SF Pro，代码区使用 Menlo。

右栏的「查找结果」按原文精确查找，包含折叠处和 JSONPath 查询结果。按 ⌘F 聚焦查找框，按回车或 Shift＋回车在结果之间循环跳转，也可以点击方向按钮。跳到折叠处时会展开对应内容。

顶栏的「代码字号」同步调整左右代码区。「新建窗口」或 ⌘N 会打开空白窗口并沿用当前字号，各窗口独立编辑和关闭。

输入上限为 1 MiB，最大嵌套深度为 128 层，输出上限为 4 MiB。上限内的结果均可滚动查看，界面只渲染当前滚动区域。超长单行在右侧分段显示，复制时仍使用完整结果。

## JSONPath 查询

载入示例后，在输出栏底部输入 `$.任务[*].名称`。匹配项会以 JSON 数组显示，点击「复制匹配」可复制完整数组。查询随输入更新，按回车可立即执行，清除路径可返回普通格式化结果。

- `$.任务[0].名称` 读取首条任务的名称。
- `$..名称` 递归查找名称字段。
- `$.任务[?@.完成 == true].名称` 查询已完成任务的名称。

路径无效时会显示错误列。没有匹配时显示空数组 `[]` 并禁用复制。查询允许最多 4 KiB 的路径，执行复杂查询时可能触发计算上限。查询同一对象里的重复键时采用最后一个值。匹配结果保留长整数，超出 64 位整数范围的数值筛选会受查询引擎的浮点精度影响。

## 测试与打包

```sh
cargo fmt --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo install cargo-bundle --version 0.12.0 --locked
cargo bundle --release --target aarch64-apple-darwin --format osx
```

打包产物位于 `target/aarch64-apple-darwin/release/bundle/osx/xUtils.app`，可在 Finder 中打开。供本机试用的应用可以通过以下命令进行临时签名。

```sh
codesign --force --sign - target/aarch64-apple-darwin/release/bundle/osx/xUtils.app
```

## 代码入口

- `src/main.rs` 创建桌面窗口。
- `src/app.rs` 管理输入、输出、后台任务和剪贴板。
- `src/json.rs` 校验、格式化、压缩和查询 JSON。
- `src/editor.rs` 绘制编辑器、高亮、行号和折叠。
- `src/search.rs` 管理结果文本匹配和跳转顺序。
