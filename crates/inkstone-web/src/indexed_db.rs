use async_lock::Mutex;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{IdbDatabase, IdbOpenDbRequest, IdbRequest, IdbTransaction, IdbTransactionMode};

#[derive(Clone)]
pub struct IndexedDb {
    db: IdbDatabase,
}

thread_local! {
    static DOCUMENT_LOCKS: RefCell<HashMap<String, Rc<Mutex<()>>>> = RefCell::new(HashMap::new());
    static VAULT_KEY: Cell<Option<(uuid::Uuid, [u8; 32])>> = const { Cell::new(None) };
}

pub fn set_vault_key(key: Option<(uuid::Uuid, [u8; 32])>) {
    VAULT_KEY.with(|cell| cell.set(key));
}

fn record_key(storage_key: &str) -> Result<Option<[u8; 32]>, String> {
    let Some(workspace) = storage_key
        .split_once('/')
        .and_then(|(workspace, _)| uuid::Uuid::parse_str(workspace).ok())
    else {
        return Ok(None);
    };
    match VAULT_KEY.with(Cell::get) {
        Some((id, key)) if id == workspace => Ok(Some(key)),
        _ => Err("vault key unavailable for local document".into()),
    }
}

fn encode(storage_key: &str, json: &str) -> Result<JsValue, JsValue> {
    Ok(match record_key(storage_key)? {
        Some(key) => js_sys::Uint8Array::from(
            inkstone_core::crypto::seal_local(
                &key,
                json.as_bytes(),
                &inkstone_core::crypto::local_record_aad(storage_key),
            )?
            .as_slice(),
        )
        .into(),
        None => JsValue::from_str(json),
    })
}

fn decode(storage_key: &str, value: JsValue) -> Result<Option<String>, JsValue> {
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    if let Some(json) = value.as_string() {
        return Ok(Some(json));
    }
    let raw = js_sys::Uint8Array::new(&value).to_vec();
    let aad = inkstone_core::crypto::local_record_aad(storage_key);
    let json = inkstone_core::crypto::open_local(record_key(storage_key)?.as_ref(), raw, &aad)?;
    String::from_utf8(json)
        .map(Some)
        .map_err(|e| JsValue::from_str(&e.to_string()))
}

async fn wait_for_request(request: IdbRequest) -> Result<JsValue, JsValue> {
    let (tx, rx) = futures_channel::oneshot::channel::<Result<JsValue, JsValue>>();
    let tx = Rc::new(RefCell::new(Some(tx)));

    let tx_success = tx.clone();
    let on_success = Closure::wrap(Box::new(move |event: web_sys::Event| {
        let request: IdbRequest = event.target().unwrap().unchecked_into();
        let result = request.result().unwrap();
        if let Some(tx) = tx_success.borrow_mut().take() {
            let _ = tx.send(Ok(result));
        }
    }) as Box<dyn FnMut(web_sys::Event)>);
    request.set_onsuccess(Some(on_success.as_ref().unchecked_ref()));

    let tx_error = tx.clone();
    let on_error = Closure::wrap(Box::new(move |event: web_sys::Event| {
        let request: IdbRequest = event.target().unwrap().unchecked_into();
        let err = request
            .error()
            .unwrap()
            .map(|e| JsValue::from(e))
            .unwrap_or_else(|| JsValue::from_str("Request failed"));
        if let Some(tx) = tx_error.borrow_mut().take() {
            let _ = tx.send(Err(err));
        }
    }) as Box<dyn FnMut(web_sys::Event)>);
    request.set_onerror(Some(on_error.as_ref().unchecked_ref()));

    let res = rx
        .await
        .map_err(|_| JsValue::from_str("Oneshot sender dropped"))?;

    drop(on_success);
    drop(on_error);

    res
}

async fn wait_for_transaction(tx: IdbTransaction) -> Result<(), JsValue> {
    let (oneshot_tx, oneshot_rx) = futures_channel::oneshot::channel::<Result<(), JsValue>>();
    let oneshot_tx = Rc::new(RefCell::new(Some(oneshot_tx)));

    let tx_success = oneshot_tx.clone();
    let on_complete = Closure::wrap(Box::new(move |_event: web_sys::Event| {
        if let Some(otx) = tx_success.borrow_mut().take() {
            let _ = otx.send(Ok(()));
        }
    }) as Box<dyn FnMut(web_sys::Event)>);
    tx.set_oncomplete(Some(on_complete.as_ref().unchecked_ref()));

    let tx_error = oneshot_tx.clone();
    let on_error = Closure::wrap(Box::new(move |event: web_sys::Event| {
        let target = event.target().unwrap();
        let tx: IdbTransaction = target.unchecked_into();
        let err = tx
            .error()
            .map(|e| JsValue::from(e))
            .unwrap_or_else(|| JsValue::from_str("Transaction failed"));
        if let Some(otx) = tx_error.borrow_mut().take() {
            let _ = otx.send(Err(err));
        }
    }) as Box<dyn FnMut(web_sys::Event)>);
    tx.set_onerror(Some(on_error.as_ref().unchecked_ref()));

    let tx_abort = oneshot_tx.clone();
    let on_abort = Closure::wrap(Box::new(move |_event: web_sys::Event| {
        if let Some(otx) = tx_abort.borrow_mut().take() {
            let _ = otx.send(Err(JsValue::from_str("Transaction aborted")));
        }
    }) as Box<dyn FnMut(web_sys::Event)>);
    tx.set_onabort(Some(on_abort.as_ref().unchecked_ref()));

    let res = oneshot_rx
        .await
        .map_err(|_| JsValue::from_str("Oneshot sender dropped waiting for transaction"))?;

    drop(on_complete);
    drop(on_error);
    drop(on_abort);

    res
}

impl IndexedDb {
    pub async fn open(name: &str, version: u32) -> Result<Self, JsValue> {
        let window = web_sys::window().ok_or("No window found")?;
        let idb_factory = window.indexed_db()?.ok_or("IndexedDB not supported")?;
        let request = idb_factory.open_with_u32(name, version)?;

        let (tx, rx) = futures_channel::oneshot::channel::<Result<IdbDatabase, JsValue>>();
        let tx = Rc::new(RefCell::new(Some(tx)));

        let on_upgrade = Closure::wrap(Box::new(move |event: web_sys::IdbVersionChangeEvent| {
            let request: IdbOpenDbRequest = event.target().unwrap().unchecked_into();
            let db: IdbDatabase = request.result().unwrap().unchecked_into();
            if !db.object_store_names().contains("documents") {
                if let Err(e) = db.create_object_store("documents") {
                    web_sys::console::error_1(&e);
                }
            }
        })
            as Box<dyn FnMut(web_sys::IdbVersionChangeEvent)>);
        request.set_onupgradeneeded(Some(on_upgrade.as_ref().unchecked_ref()));

        let tx_success = tx.clone();
        let on_success = Closure::wrap(Box::new(move |event: web_sys::Event| {
            let request: IdbOpenDbRequest = event.target().unwrap().unchecked_into();
            let db: IdbDatabase = request.result().unwrap().unchecked_into();
            if let Some(tx) = tx_success.borrow_mut().take() {
                let _ = tx.send(Ok(db));
            }
        }) as Box<dyn FnMut(web_sys::Event)>);
        request.set_onsuccess(Some(on_success.as_ref().unchecked_ref()));

        let tx_error = tx.clone();
        let on_error = Closure::wrap(Box::new(move |event: web_sys::Event| {
            let request: IdbOpenDbRequest = event.target().unwrap().unchecked_into();
            let err = request
                .error()
                .unwrap()
                .map(|e| JsValue::from(e))
                .unwrap_or_else(|| JsValue::from_str("Unknown error opening DB"));
            if let Some(tx) = tx_error.borrow_mut().take() {
                let _ = tx.send(Err(err));
            }
        }) as Box<dyn FnMut(web_sys::Event)>);
        request.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let res = rx
            .await
            .map_err(|_| JsValue::from_str("Oneshot sender dropped"))?;

        drop(on_upgrade);
        drop(on_success);
        drop(on_error);

        res.map(|db| IndexedDb { db })
    }

    pub async fn get_document_record(&self, doc_id: &str) -> Result<Option<String>, JsValue> {
        let tx = self
            .db
            .transaction_with_str_and_mode("documents", IdbTransactionMode::Readonly)?;
        let store = tx.object_store("documents")?;
        let request = store.get(&JsValue::from_str(doc_id))?;

        decode(doc_id, wait_for_request(request).await?)
    }

    pub fn close(&self) {
        self.db.close();
    }

    pub async fn put_document_record(
        &self,
        doc_id: &str,
        record_json: &str,
    ) -> Result<(), JsValue> {
        let tx = self
            .db
            .transaction_with_str_and_mode("documents", IdbTransactionMode::Readwrite)?;
        let store = tx.object_store("documents")?;

        let request =
            store.put_with_key(&encode(doc_id, record_json)?, &JsValue::from_str(doc_id))?;

        wait_for_request(request).await?;
        wait_for_transaction(tx).await?;
        Ok(())
    }

    pub async fn update_document_record<F>(&self, doc_id: &str, update: F) -> Result<(), JsValue>
    where
        F: FnOnce(Option<String>) -> Result<String, JsValue>,
    {
        let lock = DOCUMENT_LOCKS.with(|locks| {
            locks
                .borrow_mut()
                .entry(doc_id.to_string())
                .or_insert_with(|| Rc::new(Mutex::new(())))
                .clone()
        });
        let _guard = lock.lock().await;
        let tx = self
            .db
            .transaction_with_str_and_mode("documents", IdbTransactionMode::Readwrite)?;
        let store = tx.object_store("documents")?;
        let current = decode(
            doc_id,
            wait_for_request(store.get(&JsValue::from_str(doc_id))?).await?,
        )?;
        let next = encode(doc_id, &update(current)?)?;
        wait_for_request(store.put_with_key(&next, &JsValue::from_str(doc_id))?).await?;
        wait_for_transaction(tx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_active_vault_seals_its_own_records() {
        let workspace = uuid::Uuid::from_u128(5);
        let own = format!("{workspace}/doc");
        set_vault_key(None);
        assert_eq!(record_key("local/doc"), Ok(None));
        assert!(record_key(&own).is_err());
        set_vault_key(Some((workspace, [9; 32])));
        assert_eq!(record_key(&own), Ok(Some([9; 32])));
        assert!(record_key(&format!("{}/doc", uuid::Uuid::from_u128(6))).is_err());
        assert_eq!(record_key("local/doc"), Ok(None));
        set_vault_key(None);
    }
}
