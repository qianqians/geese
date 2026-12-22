use std::any::Any;
use std::sync::Weak;

use tokio::sync::Mutex;
use net::NetWriter;
use thrift::protocol::{TCompactOutputProtocol, TSerializable};

use tracing::{trace, error};
use mongodb::bson::{doc, Document};

/// Macro that extracts the common pattern shared by most `do_*` methods:
/// trace log → downcast ev_data → call mongo operation → build callback → serialize & send.
///
/// `$ev_ident` is bound to the downcasted event data for use in `$op`.
/// `$res_ident` is bound to the operation result for use in `$cb`.
macro_rules! execute_db_operation {
    ($self_:expr, $context:expr, $ev_type:ty, $ev_ident:ident, $op:expr, $res_ident:ident, $cb:expr) => {{
        trace!("begin {}", $context);
        let $ev_ident = match $self_.ev_data.as_any().downcast_ref::<$ev_type>() {
            None => {
                error!("{} ev_data downcast failed!", $context);
                return;
            }
            Some(ev) => ev,
        };
        let $res_ident = $op;
        let cb = $cb;
        $self_.serialize_and_send(&cb, 16384, $context).await;
    }};
}

use proto::hub::{
    DbCallback, 
    AckGetGuid, 
    AckCreateObject, 
    AckUpdataObject, 
    AckFindAndModify, 
    AckRemoveObject, 
    AckGetObjectCount, 
    AckGetObjectInfo, 
    AckGetObjectInfoEnd
};

use mongo::MongoProxy;

pub enum DBEventType {
    EvGetGuid,
    EvCreateObject,
    EvUpdataObject,
    EvFindAndModify,
    EvRemoveObject,
    EvGetObjectInfo,
    EvGetObjectCount
}

pub struct DBEvGetGuid {
}

impl DBEvGetGuid {
    pub fn new() -> DBEvGetGuid {
        DBEvGetGuid {}
    }
}

pub struct DBEvCreateObject {
    pub object_info: Vec<u8>
}

impl DBEvCreateObject {
    pub fn new(_object_info:Vec<u8>) -> DBEvCreateObject {
        DBEvCreateObject {
            object_info: _object_info
        }
    }
}

pub struct DBEvUpdataObject {
    pub query_info: Vec<u8>,
    pub updata_info: Vec<u8>,
    pub upsert: bool
}

impl DBEvUpdataObject {
    pub fn new(_query_info: Vec<u8>, _updata_info: Vec<u8>, _upsert: bool) -> DBEvUpdataObject {
        DBEvUpdataObject {
            query_info: _query_info,
            updata_info: _updata_info,
            upsert: _upsert
        }
    }
}

pub struct DBEvFindAndModify {
    pub query_info: Vec<u8>, 
    pub updata_info: Vec<u8>, 
    pub _new: bool, 
    pub upsert: bool
}

impl DBEvFindAndModify {
    pub fn new(_query_info: Vec<u8>, _updata_info: Vec<u8>, _new_: bool, _upsert: bool) -> DBEvFindAndModify {
        DBEvFindAndModify {
            query_info: _query_info,
            updata_info: _updata_info,
            _new: _new_,
            upsert: _upsert
        }
    }
}

pub struct DBEvRemoveObject {
    pub query_info: Vec<u8>
}

impl DBEvRemoveObject {
    pub fn new(_query_info:Vec<u8>) -> DBEvRemoveObject {
        DBEvRemoveObject {
            query_info: _query_info
        }
    }
}

pub struct DBEvGetObjectInfo {
    pub query_info: Vec<u8>, 
    pub skip: u32, 
    pub limit: u32, 
    pub sort: String, 
    pub ascending: bool
}

impl DBEvGetObjectInfo {
    pub fn new(_query_info:Vec<u8>, _skip: i32, _limit: i32, _sort: String, _ascending: bool) -> DBEvGetObjectInfo {
        DBEvGetObjectInfo {
            query_info: _query_info,
            // 负数 i32 强转 u32 会变成巨大值（4294967295），先把非法值归零。
            skip: _skip.max(0) as u32,
            limit: _limit.max(0) as u32,
            sort: _sort,
            ascending: _ascending
        }
    }
}

pub struct DBEvGetObjectCount {
    pub query_info: Vec<u8>
}

impl DBEvGetObjectCount {
    pub fn new(_query_info:Vec<u8>) -> DBEvGetObjectCount {
        DBEvGetObjectCount {
            query_info: _query_info
        }
    }
}

/// DBEvent 事件数据的类型安全 trait。
/// 要求 Send 以确保可跨线程传递，并提供 Any 向下转型能力。
pub trait DBEventData: Any + Send {
    fn as_any(&self) -> &dyn Any;
    fn event_type(&self) -> DBEventType;
}

macro_rules! impl_db_event_data {
    ($ty:ty, $event_type:expr) => {
        impl DBEventData for $ty {
            fn as_any(&self) -> &dyn Any {
                self
            }

            fn event_type(&self) -> DBEventType {
                $event_type
            }
        }
    };
}

impl_db_event_data!(DBEvGetGuid, DBEventType::EvGetGuid);
impl_db_event_data!(DBEvCreateObject, DBEventType::EvCreateObject);
impl_db_event_data!(DBEvUpdataObject, DBEventType::EvUpdataObject);
impl_db_event_data!(DBEvFindAndModify, DBEventType::EvFindAndModify);
impl_db_event_data!(DBEvRemoveObject, DBEventType::EvRemoveObject);
impl_db_event_data!(DBEvGetObjectInfo, DBEventType::EvGetObjectInfo);
impl_db_event_data!(DBEvGetObjectCount, DBEventType::EvGetObjectCount);

pub struct DBEvent {
    pub send_proxy: Weak<Mutex<Box<dyn NetWriter + Send + 'static>>>,
    pub ev_type: DBEventType,
    pub db: String,
    pub collection: String,
    pub callback_id: String,
    pub ev_data: Box<dyn DBEventData>
}

impl DBEvent {
    pub fn new(_send_proxy: Weak<Mutex<Box<dyn NetWriter + Send + 'static>>>, _event_type: DBEventType, _db: String, _collection: String,  _callback_id: String, _ev_data: Box<dyn DBEventData>) -> DBEvent {
        // The payload is authoritative. Keeping the event tag derived from the
        // concrete payload prevents a mismatched tag from making downcast fail.
        let event_type = _ev_data.event_type();
        DBEvent {
            send_proxy: _send_proxy,
            ev_type: event_type,
            db: _db,
            collection: _collection,
            callback_id: _callback_id,
            ev_data: _ev_data
        }
    }

    async fn serialize_and_send(&self, cb: &DbCallback, _buffer_cap: usize, context: &str) {
        // 复用缓冲 + 自动扩容（原来每条消息预分配 buffer_cap 字节，最大 16MB，
        // 而且超过容量会被静默截断）
        let tx_buf = net::vec_transport::new_buf();
        match self.send_proxy.upgrade() {
            Some(p) => {
                net::vec_transport::send_via_buffer(&p, &tx_buf, |transport| {
                    let mut o_prot = TCompactOutputProtocol::new(transport);
                    DbCallback::write_to_out_protocol(cb, &mut o_prot).is_ok()
                }).await;
            }
            None => error!("{} send_proxy is destroy!", context),
        }
    }

    async fn send_batched_docs(&self, p_send: &mut Box<dyn NetWriter + Send + 'static>, cb: &DbCallback, _buffer_cap: usize) {
        // 同上：可复用缓冲 + 自动扩容
        let tx_buf = net::vec_transport::new_buf();
        if let Some(mut bytes) = net::vec_transport::serialize_to_bytes(&tx_buf, |transport| {
            let mut o_prot = TCompactOutputProtocol::new(transport);
            DbCallback::write_to_out_protocol(cb, &mut o_prot).is_ok()
        }) {
            let _ = p_send.send(&bytes).await;
            bytes.clear();
        }
    }

    async fn do_get_guid(&mut self, mongo_proxy: &mut MongoProxy) {
        trace!("begin do_get_guid");
        let guid = mongo_proxy.get_guid(self.db.to_string(), self.collection.to_string()).await;
        let cb = DbCallback::GetGuid(AckGetGuid::new(self.callback_id.to_string(), guid));
        self.serialize_and_send(&cb, 16384, "do_get_guid").await;
    }

    async fn do_create_object(&mut self, mongo_proxy: &mut MongoProxy) {
        execute_db_operation!(self, "do_create_object", DBEvCreateObject,
            ev_data, mongo_proxy.save(self.db.to_string(), self.collection.to_string(), &ev_data.object_info).await,
            result, DbCallback::CreateObject(AckCreateObject::new(self.callback_id.to_string(), result)));
    }

    async fn do_updata_object(&mut self, mongo_proxy: &mut MongoProxy) {
        execute_db_operation!(self, "do_updata_object", DBEvUpdataObject,
            ev_data, mongo_proxy.update(self.db.to_string(), self.collection.to_string(), &ev_data.query_info, &ev_data.updata_info, ev_data.upsert).await,
            result, DbCallback::UpdataObject(AckUpdataObject::new(self.callback_id.to_string(), result)));
    }

    async fn send_docs_batch(&self, p_send: &mut Box<dyn NetWriter + Send + 'static>, docs: Vec<Document>) {
        let doc = doc!{"__list__": docs};
        let mut bin: Vec<u8> = Vec::new();
        if let Err(e) = doc.to_writer(&mut bin) {
            error!("do_get_object_info encode batch err:{}!", e);
            return;
        }
        let wsize = (bin.len() + 2047) / 1024 * 1024;
        let cb = DbCallback::GetObjectInfo(AckGetObjectInfo::new(self.callback_id.to_string(), bin));
        self.send_batched_docs(p_send, &cb, wsize).await;
    }

    async fn do_find_and_modify(&mut self, mongo_proxy:&mut MongoProxy) {
        trace!("begin do_find_and_modify");
        let p_ev_data = self.ev_data.as_any().downcast_ref::<DBEvFindAndModify>();
        let ev_data = match p_ev_data {
            None => {
                error!("do_find_and_modify p_ev_data is null!");
                return;
            },
            Some(p) => p
        };
        let result = mongo_proxy.find_and_modify(self.db.to_string(), self.collection.to_string(), &ev_data.query_info, &ev_data.updata_info, ev_data._new, ev_data.upsert).await;
        let opt_doc = match result {
            Err(err) => {
                error!("do_find_and_modify find_and_modify err:{}!", err);
                // 必须回包（Python 侧在 await 回调，不回包会永久挂起）；空文档等价于没找到。
                None
            },
            Ok(v) => v
        };
        let doc = match opt_doc {
            None => doc!{},
            Some(v) => v
        };
        let mut bin: Vec<u8> = Vec::new();
        let _ = doc.to_writer(&mut bin);
        let wsize = (bin.len() + 2047) / 1024 * 1024;
        let cb = DbCallback::FindAndModify(AckFindAndModify::new(self.callback_id.to_string(), bin));
        self.serialize_and_send(&cb, wsize, "do_find_and_modify").await;
    }

    async fn do_remove_object(&mut self, mongo_proxy: &mut MongoProxy) {
        execute_db_operation!(self, "do_remove_object", DBEvRemoveObject,
            ev_data, mongo_proxy.remove(self.db.to_string(), self.collection.to_string(), &ev_data.query_info).await,
            result, DbCallback::RemoveObject(AckRemoveObject::new(self.callback_id.to_string(), result)));
    }

    async fn do_get_object_info(&mut self, mongo_proxy:&mut MongoProxy) {
        trace!("begin do_get_object_info");
        let p_ev_data = self.ev_data.as_any().downcast_ref::<DBEvGetObjectInfo>();
        let ev_data = match p_ev_data {
            None => {
                error!("do_get_object_info p_ev_data is null!");
                return;
            },
            Some(p) => p
        };
        let result = mongo_proxy.find(self.db.to_string(), self.collection.to_string(), &ev_data.query_info, ev_data.skip, ev_data.limit, ev_data.sort.to_string(), ev_data.ascending).await;
        let docs = match result {
            Err(err) => {
                error!("do_get_object_info find err:{}!", err);
                // 必须回空列表 + End（Python 的 get_object_info/get_object_one 在等回调，
                // 旧代码直接 return 会让 Future 永久挂起且回调字典泄漏）。
                Vec::new()
            },
            Ok(v) => v
        };
        if let Some(p) = self.send_proxy.upgrade() {
            let mut p_send = p.as_ref().lock().await;
            if docs.is_empty() {
                self.send_docs_batch(&mut p_send, Vec::new()).await;
            }
            else {
                // 分批发送（每批最多 64 条）：避免整表塞进一个 BSON 文档超过 16MB 上限
                // 导致 to_writer 失败/截断；Python 侧回调会按批合并。
                let mut batch: Vec<Document> = Vec::with_capacity(64);
                for d in docs {
                    batch.push(d);
                    if batch.len() >= 64 {
                        self.send_docs_batch(&mut p_send, std::mem::take(&mut batch)).await;
                    }
                }
                if !batch.is_empty() {
                    self.send_docs_batch(&mut p_send, batch).await;
                }
            }
            let cb = DbCallback::GetObjectInfoEnd(AckGetObjectInfoEnd::new(self.callback_id.to_string()));
            self.send_batched_docs(&mut p_send, &cb, 1024).await;
        }
        else {
            error!("do_get_object_info send_proxy is destory!");
        }
    }

    async fn do_get_object_count(&mut self, mongo_proxy: &mut MongoProxy) {
        execute_db_operation!(self, "do_get_object_count", DBEvGetObjectCount,
            ev_data, mongo_proxy.count(self.db.to_string(), self.collection.to_string(), &ev_data.query_info).await,
            result, DbCallback::GetObjectCount(AckGetObjectCount::new(self.callback_id.to_string(), result)));
    }

    pub async fn do_event(&mut self, mongo_proxy:&mut MongoProxy) {
        match self.ev_type {
            DBEventType::EvGetGuid => self.do_get_guid(mongo_proxy).await,
            DBEventType::EvCreateObject => self.do_create_object(mongo_proxy).await,
            DBEventType::EvUpdataObject => self.do_updata_object(mongo_proxy).await,
            DBEventType::EvFindAndModify => self.do_find_and_modify(mongo_proxy).await,
            DBEventType::EvRemoveObject => self.do_remove_object(mongo_proxy).await,
            DBEventType::EvGetObjectInfo => self.do_get_object_info(mongo_proxy).await,
            DBEventType::EvGetObjectCount => self.do_get_object_count(mongo_proxy).await
        }
    }
}