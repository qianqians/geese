use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::types::PyBytes;
use tracing::{trace, warn, error};

// gate msg
use proto::hub::{
    ClientRequestLogin,
    ClientRequestReconnect,
    TransferEntityControl,
    ClientRequestService,
    KickOffClient,
    ClientDisconnnect,
    ClientCallRpc,
    ClientCallRsp,
    ClientCallErr,
    ClientCallNtf,
};


pub struct GateCallbackMsgHandle {}

impl GateCallbackMsgHandle {
    pub fn new() -> Arc<GateCallbackMsgHandle> {
        // ⚠ 故意**不套锁**：这是个空结构体，锁什么也没保护，却总被"持着锁去调 Python 回调"。
        //   把 Mutex 去掉，这个坏形状在类型上就不可能再写出来（H-E）。
        Arc::new(GateCallbackMsgHandle{})
    }

    pub fn do_client_request_login(&self, py: Python<'_>, py_handle: Py<PyAny>, ev: ClientRequestLogin) {
        trace!("do_client_request_login begin py_handle:{}!", py_handle);

        let gate_name = match ev.gate_name {
            Some(v) => v,
            None => {
                warn!("Missing required field 'gate_name' in ClientRequestLogin, skipping");
                return;
            }
        };
        let conn_id = match ev.conn_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'conn_id' in ClientRequestLogin, skipping");
                return;
            }
        };
        let sdk_uuid = match ev.sdk_uuid {
            Some(v) => v,
            None => {
                warn!("Missing required field 'sdk_uuid' in ClientRequestLogin, skipping");
                return;
            }
        };
        let argvs = ev.argvs.unwrap_or_default();

        let argvs = (
            gate_name,
            conn_id,
            sdk_uuid,
            PyBytes::new(py, &argvs),
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_request_login", argvs) {
            error!("do_client_request_login failed: {}", e);
        }
    }

    pub fn do_client_request_reconnect(&self, py: Python<'_>, py_handle: Py<PyAny>, ev: ClientRequestReconnect) {
        trace!("do_client_request_reconnect begin!");

        let gate_name = match ev.gate_name {
            Some(v) => v,
            None => {
                warn!("Missing required field 'gate_name' in ClientRequestReconnect, skipping");
                return;
            }
        };
        let conn_id = match ev.conn_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'conn_id' in ClientRequestReconnect, skipping");
                return;
            }
        };
        let account_id = match ev.account_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'account_id' in ClientRequestReconnect, skipping");
                return;
            }
        };
        let argvs = ev.argvs.unwrap_or_default();

        let argvs = (
            gate_name,
            conn_id,
            account_id,
            argvs,
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_request_reconnect", argvs) {
            error!("do_client_request_reconnect failed: {}", e);
        }
    }

    pub fn do_transfer_entity_control(&self, py: Python<'_>, py_handle: Py<PyAny>, ev: TransferEntityControl) {
        trace!("do_transfer_entity_control begin!");

        let entity_id = match ev.entity_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'entity_id' in TransferEntityControl, skipping");
                return;
            }
        };
        let is_main = ev.is_main.unwrap_or_default();
        let is_reconnect = ev.is_reconnect.unwrap_or_default();
        let gate_name = match ev.gate_name {
            Some(v) => v,
            None => {
                warn!("Missing required field 'gate_name' in TransferEntityControl, skipping");
                return;
            }
        };
        let conn_id = match ev.conn_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'conn_id' in TransferEntityControl, skipping");
                return;
            }
        };

        let argvs = (
            entity_id,
            is_main,
            is_reconnect,
            gate_name,
            conn_id,
        );

        if let Err(e) = py_handle.call_method1(py, "on_transfer_entity_control", argvs) {
            error!("do_transfer_entity_control failed: {}", e);
        }
    }

    pub fn do_client_kick_off(&self, py: Python<'_>, py_handle: Py<PyAny>, gate_name: String, ev: KickOffClient) {
        trace!("do_client_kick_off begin!");

        let conn_id = match ev.conn_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'conn_id' in KickOffClient, skipping");
                return;
            }
        };

        let argvs = (
            gate_name,
            conn_id,
        );

        if let Err(e) = py_handle.call_method1(py, "on_kick_off_client", argvs) {
            error!("do_client_kick_off failed: {}", e);
        }
    }

    pub fn do_client_disconnnect(&self, py: Python<'_>, py_handle: Py<PyAny>, gate_name: String, ev: ClientDisconnnect) {
        trace!("do_client_disconnnect begin!");

        let conn_id = match ev.conn_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'conn_id' in ClientDisconnnect, skipping");
                return;
            }
        };

        let argvs = (
            gate_name,
            conn_id,
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_disconnnect", argvs) {
            error!("do_client_disconnnect failed: {}", e);
        }
    }

    pub fn do_client_request_service(&self, py: Python<'_>, py_handle: Py<PyAny>, gate_name: String, ev: ClientRequestService) {
        trace!("do_client_request_service begin!");

        let service_name = match ev.service_name {
            Some(v) => v,
            None => {
                warn!("Missing required field 'service_name' in ClientRequestService, skipping");
                return;
            }
        };
        let conn_id = match ev.conn_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'conn_id' in ClientRequestService, skipping");
                return;
            }
        };
        let argvs = ev.argvs.unwrap_or_default();

        let argvs = (
            service_name,
            gate_name,
            conn_id,
            argvs,
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_request_service", argvs) {
            error!("do_client_request_service failed: {}", e);
        }
    }

    pub fn do_client_call_rpc(&self, py: Python<'_>, py_handle: Py<PyAny>, gate_name: String, ev: ClientCallRpc) {
        trace!("do_client_call_rpc begin!");

        let conn_id = match ev.conn_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'conn_id' in ClientCallRpc, skipping");
                return;
            }
        };
        let entity_id = match ev.entity_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'entity_id' in ClientCallRpc, skipping");
                return;
            }
        };
        let msg_cb_id = ev.msg_cb_id.unwrap_or_default();
        let msg = match ev.message {
            Some(v) => v,
            None => {
                warn!("Missing required field 'message' in ClientCallRpc, skipping");
                return;
            }
        };
        let method = match msg.method {
            Some(v) => v,
            None => {
                warn!("Missing required field 'method' in Msg, skipping");
                return;
            }
        };
        let msg_argvs = msg.argvs.unwrap_or_default();

        let argvs = (
            gate_name,
            conn_id,
            entity_id,
            msg_cb_id,
            method,
            PyBytes::new(py, &msg_argvs),
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_call_rpc", argvs) {
            error!("do_client_call_rpc failed: {}", e);
        }
    }

    pub fn do_client_call_rsp(&self, py: Python<'_>, py_handle: Py<PyAny>, gate_name: String, ev: ClientCallRsp) {
        trace!("do_client_call_rsp begin!");

        let msg = match ev.rsp {
            Some(v) => v,
            None => {
                warn!("Missing required field 'rsp' in ClientCallRsp, skipping");
                return;
            }
        };
        let entity_id = match msg.entity_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'entity_id' in RpcRsp, skipping");
                return;
            }
        };
        let msg_cb_id = msg.msg_cb_id.unwrap_or_default();
        let msg_argvs = msg.argvs.unwrap_or_default();

        let argvs = (
            gate_name,
            entity_id,
            msg_cb_id,
            PyBytes::new(py, &msg_argvs),
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_call_rsp", argvs) {
            error!("do_client_call_rsp failed: {}", e);
        }
    }

    pub fn do_client_call_err(&self, py: Python<'_>, py_handle: Py<PyAny>, gate_name: String, ev: ClientCallErr) {
        trace!("do_client_call_err begin!");

        let msg = match ev.err {
            Some(v) => v,
            None => {
                warn!("Missing required field 'err' in ClientCallErr, skipping");
                return;
            }
        };
        let entity_id = match msg.entity_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'entity_id' in RpcErr, skipping");
                return;
            }
        };
        let msg_cb_id = msg.msg_cb_id.unwrap_or_default();
        let msg_argvs = msg.argvs.unwrap_or_default();

        let argvs = (
            gate_name,
            entity_id,
            msg_cb_id,
            PyBytes::new(py, &msg_argvs),
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_call_err", argvs) {
            error!("do_client_call_err failed: {}", e);
        }
    }

    pub fn do_client_call_ntf(&self, py: Python<'_>, py_handle: Py<PyAny>, gate_name: String, ev: ClientCallNtf) {
        trace!("do_client_call_ntf begin!");

        let entity_id = match ev.entity_id {
            Some(v) => v,
            None => {
                warn!("Missing required field 'entity_id' in ClientCallNtf, skipping");
                return;
            }
        };
        let msg = match ev.message {
            Some(v) => v,
            None => {
                warn!("Missing required field 'message' in ClientCallNtf, skipping");
                return;
            }
        };
        let method = match msg.method {
            Some(v) => v,
            None => {
                warn!("Missing required field 'method' in Msg, skipping");
                return;
            }
        };
        let msg_argvs = msg.argvs.unwrap_or_default();

        let argvs = (
            gate_name,
            entity_id,
            method,
            PyBytes::new(py, &msg_argvs),
        );

        if let Err(e) = py_handle.call_method1(py, "on_client_call_ntf", argvs) {
            error!("do_client_call_ntf failed: {}", e);
        }
    }
}
