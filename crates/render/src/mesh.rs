use std::sync::atomic::{AtomicU64, Ordering};

use cgmath::{Point3, Vector2, Vector3};

use crate::MaterialHandle;

/// 网格身份：构造时从全局计数器分配，**与内存地址无关**。
///
/// GPU 侧的顶点/索引缓冲缓存以此为键。用地址做键会在「旧网格释放、新网格落到同一地址」
/// 时命中旧条目而画出上一套几何；用单调递增的 id 则不可能撞车，调用方也不需要再靠
/// 「让旧网格永不释放」来规避。
///
/// 约定：**身份在构造时固定**。要换几何就换一个 `ModelMesh`（得到新 id），不要在场景里
/// 就地改 `vertices` / `indices`——那些改动不会被重新上传（顶点数据在场景生命周期内视为
/// 不可变：蒙皮在 GPU、morph 未接线）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshId(pub u64);

impl MeshId {
    /// 分配一个新的网格身份。正常路径由 [`ModelMesh::new`] 调用；手工构造 `ModelMesh`
    /// 字面量时才需要直接用它。
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// 单个 LOD 级别的描述。
#[derive(Clone, Debug)]
pub struct LodLevel {
    /// 切换到该级别的相机距离阈值（世界空间单位）
    pub distance: f32,
    /// 该级别使用的变体索引（0 = 原始 full mesh, 1+ = 简化变体）
    pub variant_index: usize,
    /// 该级别的索引数量（用于 draw 调用）
    pub index_count: u32,
}

/// 一个顶点的逐属性取值（**不参与存储**，由 [`MeshVertices::iter`] 按需组装）。
///
/// 存储侧是分平面数组；CPU 消费者（AABB / navmesh / 换网格 / 统计）用这个类型读。
#[derive(Clone, Copy, Debug)]
pub struct Vertex {
    pub position: Point3<f32>,
    pub normal: Vector3<f32>,
    pub uv: Vector2<f32>,
    pub tangent: [f32; 4],
    /// 与 GPU 的 `Uint32x4` 同宽：导入时一次性把 u8/u16 提升上来，上传时零转换。
    pub joints: [u32; 4],
    pub weights: [f32; 4],
}

/// 分平面（planar）顶点数据：每个属性一条连续数组。
///
/// 这样 GPU 侧「分离布局」可以直接逐平面 `memcpy` 上传；「交错布局」则在上传时把平面合并成
/// `GpuVertex`。反过来（AoS 存储 + 分离上传）会在上传阶段付一次重排，且 CPU 侧也没有别的收益。
///
/// **不变量**：参与渲染的平面长度都等于 [`Self::len`]（`positions` 的长度）。导入时缺属性一律
/// 填默认值，所以平面永远满长——「属性可选」是另一个变体维度，不在这里表达。
#[derive(Clone, Debug, Default)]
pub struct MeshVertices {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub tangents: Vec<[f32; 4]>,
    pub joints: Vec<[u32; 4]>,
    pub weights: Vec<[f32; 4]>,
}

impl MeshVertices {
    pub fn new() -> Self {
        Self::default()
    }

    /// 顶点数（以位置平面为准）。
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    /// 追加一个顶点（同时写满六个平面）。
    pub fn push(&mut self, vertex: Vertex) {
        self.positions.push([
            vertex.position.x,
            vertex.position.y,
            vertex.position.z,
        ]);
        self.normals.push([
            vertex.normal.x,
            vertex.normal.y,
            vertex.normal.z,
        ]);
        self.uvs.push([vertex.uv.x, vertex.uv.y]);
        self.tangents.push(vertex.tangent);
        self.joints.push(vertex.joints);
        self.weights.push(vertex.weights);
    }

    /// 批量追加（各平面 `reserve` 一次，避免逐顶点扩容）。
    pub fn extend(&mut self, vertices: impl IntoIterator<Item = Vertex>) {
        let mut vertices = vertices.into_iter();
        let (lower, _) = vertices.size_hint();
        self.positions.reserve(lower);
        for vertex in vertices {
            self.push(vertex);
        }
    }

    /// 第一个顶点（换网格时用来判空）。
    pub fn first(&self) -> Option<Vertex> {
        (!self.is_empty()).then(|| self.iter().next().expect("non-empty"))
    }

    /// 第 `index` 个顶点的位置。
    pub fn position(&self, index: usize) -> [f32; 3] {
        self.positions[index]
    }

    /// 逐顶点视图。CPU 消费者用它读，不参与上传。
    pub fn iter(&self) -> impl Iterator<Item = Vertex> + '_ {
        (0..self.len()).map(move |i| Vertex {
            position: Point3::new(
                self.positions[i][0],
                self.positions[i][1],
                self.positions[i][2],
            ),
            normal: Vector3::new(
                self.normals[i][0],
                self.normals[i][1],
                self.normals[i][2],
            ),
            uv: Vector2::new(self.uvs[i][0], self.uvs[i][1]),
            tangent: self.tangents[i],
            joints: self.joints[i],
            weights: self.weights[i],
        })
    }

    /// 六个平面长度是否一致（导入/生成器的自检点）。
    pub fn is_consistent(&self) -> bool {
        let len = self.len();
        self.normals.len() == len
            && self.uvs.len() == len
            && self.tangents.len() == len
            && self.joints.len() == len
            && self.weights.len() == len
    }
}

#[derive(Clone)]
pub struct ModelMesh {
    /// 身份（构造时分配，`Clone` 会沿用同一个 id——同内容共享同一份 GPU 缓冲是正确的）。
    pub id: MeshId,
    /// 分平面顶点数据。
    pub vertices: MeshVertices,
    pub indices: Vec<u32>,
    /// 顶点数据的存储布局：来自源（glTF 的 bufferView 形状），决定 GPU 侧一条还是六条 buffer。
    pub vertex_layout: crate::VertexLayoutKind,
    pub material: Option<MaterialHandle>,
    pub skin: Option<SkinHandle>,
    pub flags: MeshFlags,
    /// LOD 级别列表（距离阈值降序排列）。空 = 单级 LOD（默认）。
    /// Feature gate: `lod`（默认禁用）。
    pub lod_levels: Vec<LodLevel>,
}

impl ModelMesh {
    pub fn new() -> Self {
        ModelMesh {
            id: MeshId::next(),
            vertices: MeshVertices::new(),
            indices: Vec::new(),
            vertex_layout: crate::VertexLayoutKind::Interleaved,
            material: None,
            skin: None,
            flags: MeshFlags::default(),
            lod_levels: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SkinHandle(pub usize);

#[derive(Clone, Copy, Debug, Default)]
pub struct MeshFlags {
    pub has_normals: bool,
    pub has_uv0: bool,
    pub has_tangents: bool,
    pub has_skin: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use cgmath::{Point3, Vector2, Vector3};

    fn vertex(x: f32) -> Vertex {
        Vertex {
            position: Point3::new(x, 0.0, 0.0),
            normal: Vector3::new(0.0, 1.0, 0.0),
            uv: Vector2::new(0.0, 0.0),
            tangent: [1.0, 0.0, 0.0, 1.0],
            joints: [0; 4],
            weights: [1.0, 0.0, 0.0, 0.0],
        }
    }

    fn mesh() -> ModelMesh {
        let mut mesh = ModelMesh::new();
        mesh.vertices.push(vertex(0.0));
        mesh.indices.push(0);
        mesh
    }

    /// 分平面存储的不变量：`push` 后六个平面长度一致，`iter` 能还原出写入的值。
    #[test]
    fn planar_vertices_stay_consistent() {
        let mut vertices = MeshVertices::new();
        assert!(vertices.is_consistent());
        assert_eq!(vertices.len(), 0);
        assert!(vertices.first().is_none());

        vertices.push(vertex(1.0));
        vertices.push(vertex(2.0));
        assert!(vertices.is_consistent(), "六个平面必须等长");
        assert_eq!(vertices.len(), 2);
        assert_eq!(vertices.positions[1], [2.0, 0.0, 0.0]);

        let restored: Vec<_> = vertices.iter().collect();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].position.x, 1.0);
        assert_eq!(restored[1].position.x, 2.0);
        assert_eq!(restored[0].joints, [0; 4]);
        assert_eq!(vertices.first().map(|v| v.position.x), Some(1.0));

        // 只写一半平面就是坏数据（导入/生成器的自检点）
        vertices.uvs.pop();
        assert!(!vertices.is_consistent());
    }

    /// 键是身份而不是地址：网格搬家（地址变）键不变，另一个网格（内容相同）键不同。
    ///
    /// 这条是「缓存命中后不再重传」的前提——旧实现用 `(顶点指针, 长度)` 做键，
    /// 既会因搬家而丢缓存，也会因指针复用而命中别人的缓冲。
    #[test]
    fn mesh_key_follows_identity_not_address() {
        let mesh = mesh();
        let key = crate::common::compute_mesh_key(&mesh);

        // 换一块内存（地址肯定变了），键必须不变
        let moved = Box::new(mesh.clone());
        assert_eq!(crate::common::compute_mesh_key(&moved), key);
        assert_eq!(moved.id, mesh.id, "Clone 沿用同一个身份");

        // 内容一模一样但是另一个网格 → 另一个键（不做内容去重）
        let mut other = ModelMesh::new();
        other.vertices = moved.vertices.clone();
        other.indices = moved.indices.clone();
        assert_ne!(other.id, moved.id);
        assert_ne!(crate::common::compute_mesh_key(&other), key);

        // 同一身份下长度变了（就地改数据）→ 键也会变，旧缓冲不会被误用
        let mut mutated = moved.as_ref().clone();
        mutated.vertices.push(vertex(1.0));
        assert_ne!(crate::common::compute_mesh_key(&mutated), key);
    }
}
