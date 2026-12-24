//! 烘焙产物格式与清单（`.geese/cooked/`）。
//!
//! 这里只放纯数据与编解码，不依赖 `image`，运行时与工具都能读：
//! - [`CookManifest`]：`cook.manifest.json`，源文件 → 产物清单；
//! - 纹理产物 `*.gtex`：[`encode_gtex`] / [`decode_gtex`]；
//! - 网格产物 `*.gmesh`：[`encode_gmesh`] / [`decode_gmesh`]。
//!
//! 所有整数字段都是 little-endian；输出不含时间戳/随机数，同一输入得到同一字节。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// 烘焙产物目录（相对工程根）。
pub const COOKED_DIR: &str = ".geese/cooked";
/// 清单文件名（位于 [`COOKED_DIR`] 下）。
pub const MANIFEST_FILE: &str = "cook.manifest.json";
/// 当前清单格式版本。
pub const MANIFEST_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// 清单
// ---------------------------------------------------------------------------

/// 源资产类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CookKind {
    Texture,
    Mesh,
}

/// 一条「源文件 → 产物」记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookEntry {
    /// 源文件（相对工程根，`/` 分隔）。
    pub source: String,
    /// 源资产类型。
    pub kind: CookKind,
    /// 源文件内容哈希。
    pub source_hash: String,
    /// 烘焙设置哈希（设置变化会重新烘焙）。
    pub settings_hash: String,
    /// 产物列表（相对工程根，`/` 分隔）——当前每个源文件一个产物。
    pub outputs: Vec<String>,
}

/// `cook.manifest.json` 的顶级结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookManifest {
    pub version: u32,
    pub entries: Vec<CookEntry>,
}

impl Default for CookManifest {
    fn default() -> Self {
        Self::new()
    }
}

impl CookManifest {
    pub fn new() -> Self {
        Self {
            version: MANIFEST_VERSION,
            entries: Vec::new(),
        }
    }

    /// 按源文件（相对工程根）查找条目。
    pub fn find(&self, source: &str) -> Option<&CookEntry> {
        self.entries.iter().find(|entry| entry.source == source)
    }

    /// 规范化 JSON 文本：条目按 `source` 排序、2 空格缩进、末尾换行。
    pub fn to_json(&self) -> String {
        let mut entries = self.entries.clone();
        entries.sort_by(|a, b| a.source.cmp(&b.source));
        let sorted = CookManifest {
            version: self.version,
            entries,
        };
        let mut text = serde_json::to_string_pretty(&sorted)
            .unwrap_or_else(|_| format!("{{\"version\":{MANIFEST_VERSION},\"entries\":[]}}"));
        text.push('\n');
        text
    }

    /// 读取清单：文件不存在返回空清单；坏 JSON 或版本不识别时报错。
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("读取清单 {} 失败：{e}", path.display()))?;
        let manifest: CookManifest = serde_json::from_str(&text)
            .map_err(|e| format!("解析清单 {} 失败：{e}", path.display()))?;
        if manifest.version != MANIFEST_VERSION {
            return Err(format!(
                "清单 {} 的 version={} 不受支持（当前 {}）；删除 .geese/cooked 后重跑即可重建",
                path.display(),
                manifest.version,
                MANIFEST_VERSION
            ));
        }
        Ok(manifest)
    }

    /// 只有内容变化才写盘（原子替换）。返回值表示是否真的写了。
    pub fn save_if_changed(&self, path: &Path) -> Result<bool, String> {
        let json = self.to_json();
        if let Ok(existing) = fs::read_to_string(path) {
            if existing == json {
                return Ok(false);
            }
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
        }
        write_atomic(path, json.as_bytes())?;
        Ok(true)
    }
}

/// 清单文件完整路径。
pub fn manifest_path(project_root: &Path) -> PathBuf {
    project_root.join(COOKED_DIR).join(MANIFEST_FILE)
}

/// 产物根目录（`.geese/cooked`）。
pub fn cooked_root(project_root: &Path) -> PathBuf {
    project_root.join(COOKED_DIR)
}

/// 写文件；内容相同则不动（不刷 mtime）。返回值表示是否真的写了。
pub fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool, String> {
    if let Ok(existing) = fs::read(path) {
        if existing == bytes {
            return Ok(false);
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
    }
    write_atomic(path, bytes)?;
    Ok(true)
}

/// 原子写：先写同目录 `.tmp` 再 rename 覆盖。
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = sibling_temp_path(path);
    fs::write(&tmp, bytes).map_err(|e| format!("写 {} 失败：{e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("替换 {} 失败：{e}", path.display())
    })
}

fn sibling_temp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

// ---------------------------------------------------------------------------
// 纹理产物 .gtex
// ---------------------------------------------------------------------------

const GTEX_MAGIC: &[u8; 4] = b"GTEX";
const GTEX_VERSION: u32 = 1;

/// 纹理像素格式（与 `texture_cooker::TextureOutputFormat` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtexFormat {
    Rgba8Unorm,
    Rgba8UnormSrgb,
    Rgba8UnormPremultiplied,
    Rgb8Unorm,
}

impl GtexFormat {
    pub fn code(self) -> u8 {
        match self {
            GtexFormat::Rgba8Unorm => 0,
            GtexFormat::Rgba8UnormSrgb => 1,
            GtexFormat::Rgba8UnormPremultiplied => 2,
            GtexFormat::Rgb8Unorm => 3,
        }
    }

    pub fn from_code(code: u8) -> Result<Self, String> {
        match code {
            0 => Ok(GtexFormat::Rgba8Unorm),
            1 => Ok(GtexFormat::Rgba8UnormSrgb),
            2 => Ok(GtexFormat::Rgba8UnormPremultiplied),
            3 => Ok(GtexFormat::Rgb8Unorm),
            other => Err(format!("gtex 像素格式码 {other} 不受支持")),
        }
    }

    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            GtexFormat::Rgb8Unorm => 3,
            _ => 4,
        }
    }
}

/// 一个 mip level。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipLevel {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// 解码后的纹理产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookedTexture {
    pub width: u32,
    pub height: u32,
    pub format: GtexFormat,
    pub mips: Vec<MipLevel>,
}

/// 编码 `.gtex`（头部 24 字节 + 每 mip 16 字节目录表 + 数据）。
pub fn encode_gtex(tex: &CookedTexture) -> Vec<u8> {
    let header_len = 24 + 16 * tex.mips.len();
    let data_len: usize = tex.mips.iter().map(|mip| mip.data.len()).sum();
    let mut out = Vec::with_capacity(header_len + data_len);
    out.extend_from_slice(GTEX_MAGIC);
    out.extend_from_slice(&GTEX_VERSION.to_le_bytes());
    out.extend_from_slice(&tex.width.to_le_bytes());
    out.extend_from_slice(&tex.height.to_le_bytes());
    out.push(tex.format.code());
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(&(tex.mips.len() as u32).to_le_bytes());

    let mut offset = header_len as u32;
    for mip in &tex.mips {
        out.extend_from_slice(&mip.width.to_le_bytes());
        out.extend_from_slice(&mip.height.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&(mip.data.len() as u32).to_le_bytes());
        offset = offset.saturating_add(mip.data.len() as u32);
    }
    for mip in &tex.mips {
        out.extend_from_slice(&mip.data);
    }
    out
}

/// 解析 `.gtex`；格式不合法时报错而不是 panic。
pub fn decode_gtex(bytes: &[u8]) -> Result<CookedTexture, String> {
    let mut r = ByteReader::new(bytes);
    if r.take(4)? != GTEX_MAGIC {
        return Err("不是 gtex 文件（magic 不匹配）".to_string());
    }
    let version = r.u32()?;
    if version != GTEX_VERSION {
        return Err(format!(
            "gtex version={version} 不受支持（当前 {GTEX_VERSION}）"
        ));
    }
    let width = r.u32()?;
    let height = r.u32()?;
    let format = GtexFormat::from_code(r.u8()?)?;
    r.take(3)?;
    let mip_count = r.u32()? as usize;
    if mip_count == 0 {
        return Err("gtex 没有 mip level".to_string());
    }

    let mut metas = Vec::with_capacity(mip_count);
    for _ in 0..mip_count {
        let w = r.u32()?;
        let h = r.u32()?;
        let off = r.u32()? as usize;
        let len = r.u32()? as usize;
        metas.push((w, h, off, len));
    }

    let mut mips = Vec::with_capacity(mip_count);
    for (w, h, off, len) in metas {
        let expected = w as usize * h as usize * format.bytes_per_pixel() as usize;
        if len != expected {
            return Err(format!(
                "gtex mip {w}x{h} 长度 {len} 与格式期望 {expected} 不符"
            ));
        }
        let end = off.checked_add(len).ok_or("gtex mip 偏移溢出")?;
        if end > bytes.len() {
            return Err(format!("gtex mip 数据越界（{off}..{end} 超出 {}）", bytes.len()));
        }
        mips.push(MipLevel {
            width: w,
            height: h,
            data: bytes[off..end].to_vec(),
        });
    }

    Ok(CookedTexture {
        width,
        height,
        format,
        mips,
    })
}

// ---------------------------------------------------------------------------
// 网格产物 .gmesh
// ---------------------------------------------------------------------------

const GMESH_MAGIC: &[u8; 4] = b"GMES";
const GMESH_VERSION: u32 = 1;

/// 一个烘焙后的 primitive（已去重/重排索引/计算包围体）。
#[derive(Debug, Clone, PartialEq)]
pub struct CookedPrimitive {
    pub name: String,
    pub vertex_stride: u32,
    pub vertex_count: u32,
    pub triangle_count: u32,
    pub bounding_box_min: [f32; 3],
    pub bounding_box_max: [f32; 3],
    pub bounding_sphere_center: [f32; 3],
    pub bounding_sphere_radius: f32,
    /// 交错顶点数据（little-endian f32，布局见 `mesh_cooker` 模块文档）。
    pub vertices: Vec<u8>,
    /// 三角形索引（u32）。
    pub indices: Vec<u32>,
}

/// 解码后的网格产物（一个源模型可包含多个 primitive）。
#[derive(Debug, Clone, PartialEq)]
pub struct CookedMesh {
    pub primitives: Vec<CookedPrimitive>,
}

/// 编码 `.gmesh`。
pub fn encode_gmesh(mesh: &CookedMesh) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(GMESH_MAGIC);
    out.extend_from_slice(&GMESH_VERSION.to_le_bytes());
    out.extend_from_slice(&(mesh.primitives.len() as u32).to_le_bytes());
    for p in &mesh.primitives {
        let name = p.name.as_bytes();
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&p.vertex_stride.to_le_bytes());
        out.extend_from_slice(&p.vertex_count.to_le_bytes());
        out.extend_from_slice(&p.triangle_count.to_le_bytes());
        out.extend_from_slice(&(p.indices.len() as u32).to_le_bytes());
        for v in p.bounding_box_min {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in p.bounding_box_max {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in p.bounding_sphere_center {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&p.bounding_sphere_radius.to_le_bytes());
        out.extend_from_slice(&(p.vertices.len() as u32).to_le_bytes());
        out.extend_from_slice(&p.vertices);
        for &i in &p.indices {
            out.extend_from_slice(&i.to_le_bytes());
        }
    }
    out
}

/// 解析 `.gmesh`；格式不合法时报错而不是 panic。
pub fn decode_gmesh(bytes: &[u8]) -> Result<CookedMesh, String> {
    let mut r = ByteReader::new(bytes);
    if r.take(4)? != GMESH_MAGIC {
        return Err("不是 gmesh 文件（magic 不匹配）".to_string());
    }
    let version = r.u32()?;
    if version != GMESH_VERSION {
        return Err(format!(
            "gmesh version={version} 不受支持（当前 {GMESH_VERSION}）"
        ));
    }
    let count = r.u32()? as usize;
    let mut primitives = Vec::with_capacity(count);
    for _ in 0..count {
        let name_len = r.u32()? as usize;
        let name = String::from_utf8(r.take(name_len)?.to_vec())
            .map_err(|_| "gmesh primitive 名称不是 UTF-8".to_string())?;
        let vertex_stride = r.u32()?;
        let vertex_count = r.u32()?;
        let triangle_count = r.u32()?;
        let index_count = r.u32()?;
        let bounding_box_min = [r.f32()?, r.f32()?, r.f32()?];
        let bounding_box_max = [r.f32()?, r.f32()?, r.f32()?];
        let bounding_sphere_center = [r.f32()?, r.f32()?, r.f32()?];
        let bounding_sphere_radius = r.f32()?;
        let vertex_len = r.u32()? as usize;
        let vertices = r.take(vertex_len)?.to_vec();
        let expected_vertex_len = vertex_count as usize * vertex_stride as usize;
        if vertex_len != expected_vertex_len {
            return Err(format!(
                "gmesh {name}: 顶点字节长度 {vertex_len} 与 stride({vertex_stride})×count({vertex_count})={expected_vertex_len} 不符"
            ));
        }
        let mut indices = Vec::with_capacity(index_count as usize);
        for _ in 0..index_count {
            indices.push(r.u32()?);
        }
        primitives.push(CookedPrimitive {
            name,
            vertex_stride,
            vertex_count,
            triangle_count,
            bounding_box_min,
            bounding_box_max,
            bounding_sphere_center,
            bounding_sphere_radius,
            vertices,
            indices,
        });
    }
    if r.remaining() != 0 {
        return Err(format!("gmesh 末尾有 {} 个多余字节", r.remaining()));
    }
    Ok(CookedMesh { primitives })
}

// ---------------------------------------------------------------------------
// 字节读取辅助
// ---------------------------------------------------------------------------

struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or("文件越界")?;
        if end > self.data.len() {
            return Err(format!(
                "文件被截断：需要 {n} 字节（偏移 {}），实际总长 {}",
                self.pos,
                self.data.len()
            ));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn f32(&mut self) -> Result<f32, String> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_texture() -> CookedTexture {
        CookedTexture {
            width: 2,
            height: 2,
            format: GtexFormat::Rgba8UnormSrgb,
            mips: vec![
                MipLevel {
                    width: 2,
                    height: 2,
                    data: vec![10u8; 16],
                },
                MipLevel {
                    width: 1,
                    height: 1,
                    data: vec![20u8; 4],
                },
            ],
        }
    }

    #[test]
    fn gtex_roundtrip() {
        let tex = sample_texture();
        let bytes = encode_gtex(&tex);
        assert_eq!(decode_gtex(&bytes).unwrap(), tex);
    }

    #[test]
    fn gtex_is_deterministic() {
        let tex = sample_texture();
        assert_eq!(encode_gtex(&tex), encode_gtex(&tex));
    }

    #[test]
    fn gtex_rejects_bad_magic_and_truncation() {
        let mut bytes = encode_gtex(&sample_texture());
        bytes[0] = b'X';
        assert!(decode_gtex(&bytes).is_err());

        let bytes = encode_gtex(&sample_texture());
        assert!(decode_gtex(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode_gtex(&[]).is_err());
    }

    #[test]
    fn gmesh_roundtrip() {
        let mesh = CookedMesh {
            primitives: vec![CookedPrimitive {
                name: "tri#0".to_string(),
                vertex_stride: 12,
                vertex_count: 3,
                triangle_count: 1,
                bounding_box_min: [0.0, 0.0, 0.0],
                bounding_box_max: [1.0, 1.0, 0.0],
                bounding_sphere_center: [0.5, 0.5, 0.0],
                bounding_sphere_radius: 0.70710677,
                vertices: vec![1u8; 36],
                indices: vec![0, 1, 2],
            }],
        };
        let bytes = encode_gmesh(&mesh);
        assert_eq!(decode_gmesh(&bytes).unwrap(), mesh);
        assert!(decode_gmesh(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn manifest_json_is_sorted_and_stable() {
        let manifest = CookManifest {
            version: MANIFEST_VERSION,
            entries: vec![
                CookEntry {
                    source: "assets/textures/b.png".to_string(),
                    kind: CookKind::Texture,
                    source_hash: "bb".to_string(),
                    settings_hash: "s".to_string(),
                    outputs: vec![".geese/cooked/assets/textures/b.gtex".to_string()],
                },
                CookEntry {
                    source: "assets/textures/a.png".to_string(),
                    kind: CookKind::Texture,
                    source_hash: "aa".to_string(),
                    settings_hash: "s".to_string(),
                    outputs: vec![".geese/cooked/assets/textures/a.gtex".to_string()],
                },
            ],
        };
        let json = manifest.to_json();
        let a = json.find("assets/textures/a.png").unwrap();
        let b = json.find("assets/textures/b.png").unwrap();
        assert!(a < b, "条目应按 source 排序：{json}");
        assert!(json.ends_with('\n'));
    }

    #[test]
    fn write_if_changed_skips_identical_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/file.bin");
        assert!(write_if_changed(&path, b"abc").unwrap());
        assert!(!write_if_changed(&path, b"abc").unwrap());
        assert!(write_if_changed(&path, b"abcd").unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"abcd");
        assert!(!path.with_file_name("file.bin.tmp").exists());
    }

    #[test]
    fn save_if_changed_only_writes_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cook.manifest.json");
        let manifest = CookManifest::new();
        assert!(manifest.save_if_changed(&path).unwrap());
        assert!(!manifest.save_if_changed(&path).unwrap());
        assert_eq!(CookManifest::load(&path).unwrap(), manifest);
    }
}
