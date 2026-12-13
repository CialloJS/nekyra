//! 前端产物变了要重新嵌入。
//!
//! `rust-embed` 展开成一批 `include_bytes!`，只能跟踪「已存在文件」的内容；
//! 产物文件名带 hash，换一次构建就是换一批新文件，它察觉不到。这里显式盯住
//! 整个 dist 目录，`npm run build` 之后再 `cargo build` 才拿得到新的页面。
fn main() {
    println!("cargo:rerun-if-changed=../../webui/dist");
}
