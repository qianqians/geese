//! 窗口中文字体：egui 内置字体不含 CJK，不装就全是空框。
//!
//! 三个编辑工具用的是同一套窗口栈（`winit` + `wgpu` + `egui`），都在创建
//! `egui::Context` 后调 [`install_cjk_font`]；候选列表取各平台常见的系统中文字体，
//! 找到第一款就用它当 **兜底**（拉丁字符仍用 egui 自带字体，只是把 `cjk` 追加到
//! `Proportional` / `Monospace` 两个族的末尾）。
//!
//! 找不到任何候选时只打一条警告，界面退化成一屏空框——工具本身照常启动。

/// 候选系统中文字体，按优先级排列。
pub const CJK_FONT_CANDIDATES: &[&str] = &[
    "C:/Windows/Fonts/msyh.ttc",
    "C:/Windows/Fonts/simhei.ttf",
    "C:/Windows/Fonts/simsun.ttc",
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
];

/// 装一款系统中文字体作为兜底字体；返回实际用上的字体路径。
///
/// 返回 `None` 表示一个候选都没读到（界面中文会是空框），调用方通常不用管。
pub fn install_cjk_font(ctx: &egui::Context) -> Option<&'static str> {
    let mut fonts = egui::FontDefinitions::default();

    let Some((path, bytes)) = CJK_FONT_CANDIDATES
        .iter()
        .find_map(|path| std::fs::read(path).ok().map(|bytes| (*path, bytes)))
    else {
        log::warn!("没找到可用的系统中文字体，界面中文会显示为空框");
        return None;
    };

    fonts
        .font_data
        .insert("cjk".to_string(), egui::FontData::from_owned(bytes));
    for family in [
        egui::FontFamily::Proportional,
        egui::FontFamily::Monospace,
    ] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("cjk".to_string());
    }
    ctx.set_fonts(fonts);
    log::info!("界面中文字体：{path}");
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// 界面上真实出现过的一批汉字（材质编辑器 + 场景编辑器的标签）。
    const SAMPLE: &str = "材质编辑器 参数 金属度 粗糙度 透明度模式 场景 保存";

    /// 比例族（标签、标题）与等宽族（场景编辑器的 JSON 文本）是否都拿到了字形。
    ///
    /// egui 的字体在第一次 `Context::run` 时才建立，所以这里必须真的跑一帧。
    fn glyphs_available(ctx: &egui::Context) -> (bool, bool) {
        let probe = Cell::new((false, false));
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let proportional = ctx.fonts(|f| f.has_glyphs(&egui::FontId::proportional(14.0), SAMPLE));
            let monospace = ctx.fonts(|f| f.has_glyphs(&egui::FontId::monospace(14.0), SAMPLE));
            probe.set((proportional, monospace));
        });
        probe.get()
    }

    #[test]
    fn installed_font_provides_cjk_glyphs() {
        let ctx = egui::Context::default();

        // 前提：egui 自带字体不含 CJK，不装就是空框。
        assert_eq!(
            glyphs_available(&ctx),
            (false, false),
            "egui 自带字体竟然带中文，本测试的前提失效了"
        );

        let Some(path) = install_cjk_font(&ctx) else {
            eprintln!("没有可用的系统中文字体，跳过字形检查");
            return;
        };
        assert!(CJK_FONT_CANDIDATES.contains(&path), "命中了候选列表外的字体: {path}");
        assert_eq!(glyphs_available(&ctx), (true, true));
    }
}
