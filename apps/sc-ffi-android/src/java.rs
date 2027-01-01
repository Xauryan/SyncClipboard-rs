#![allow(unsafe_code, non_snake_case)]
use super::*;
use jni::{
    JNIEnv,
    objects::{JByteArray, JClass, JString, JValue},
    sys::{jboolean, jbyteArray, jint, jlong, jstring},
};
use sc_core::vault::LocalVaultKey;
use std::cell::RefCell;
use zeroize::Zeroizing;

fn string(env: &mut JNIEnv<'_>, s: JString<'_>) -> Result<String> {
    Ok(env.get_string(&s)?.into())
}

macro_rules! status{
    ($name:ident($env:ident $(,$arg:ident: $ty:ty)*) $call:expr)=>{
        #[unsafe(no_mangle)]
        pub extern "system" fn $name(mut $env:JNIEnv<'_>,_:JClass<'_>,$($arg:$ty),*)->jboolean{
            guarded(||{let _=&mut $env; $call?;Ok(1)})
        }
    }
}
status!(Java_dev_syncclip_Native_init(env,home:JString<'_>,invitation:JString<'_>) init(string(&mut env,home)?,string(&mut env,invitation)?));
status!(Java_dev_syncclip_Native_start(env) start_with(Some(&AndroidStore(RefCell::new(&mut env)))));
status!(Java_dev_syncclip_Native_stop(env) stop());
status!(Java_dev_syncclip_Native_awaitPending(env) await_pending());
status!(Java_dev_syncclip_Native_onNetworkChanged(env,on:jboolean) command(Command::Network(on!=0)));
status!(Java_dev_syncclip_Native_onScreenStateChanged(env,on:jboolean) command(Command::Screen(on!=0)));
status!(Java_dev_syncclip_Native_submitText(env,text:JString<'_>) submit_text(string(&mut env,text)?));
status!(Java_dev_syncclip_Native_submitFd(env,fd:jint,mime:JString<'_>,name:JString<'_>) submit_fd(abi::take_file(fd)?,string(&mut env,mime)?,string(&mut env,name)?));
status!(Java_dev_syncclip_Native_exportBlobToPath(env,id:JString<'_>,path:JString<'_>) export_blob_to_path(string(&mut env,id)?,string(&mut env,path)?));
status!(Java_dev_syncclip_Native_uiSendAction(env,json:JString<'_>) ui_send_action(string(&mut env,json)?));

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_uiPollPatch(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    ms: jint,
) -> jstring {
    guarded(|| Ok(env.new_string(ui_poll_patch(ms.max(0) as u32)?)?.into_raw()))
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_pullText(
    env: JNIEnv<'_>,
    _: JClass<'_>,
) -> jstring {
    guarded(|| Ok(env.new_string(pull_text()?)?.into_raw()))
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_waitText(
    env: JNIEnv<'_>,
    _: JClass<'_>,
) -> jstring {
    guarded(|| Ok(env.new_string(wait_text()?)?.into_raw()))
}

fn secret(env: &JNIEnv<'_>, bytes: JByteArray<'_>) -> Result<Zeroizing<Vec<u8>>> {
    let result = Zeroizing::new(env.convert_byte_array(&bytes)?);
    if !result.is_empty() {
        env.set_byte_array_region(bytes, 0, &vec![0; result.len()])?;
    }
    Ok(result)
}

// Java callbacks run synchronously on the originating JNI thread. Neither a
// Java reference nor an environment is retained by the Rust client.
struct AndroidStore<'a, 'local>(RefCell<&'a mut JNIEnv<'local>>);
impl AndroidStore<'_, '_> {
    fn invoke(&self, name: &str, input: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let mut env = self.0.borrow_mut();
        let result = (|| {
            let arg = env.byte_array_from_slice(input)?;
            let value = env
                .call_static_method(
                    "dev/syncclip/Native",
                    name,
                    "([B)[B",
                    &[JValue::Object(&arg)],
                )?
                .l()?;
            ensure!(!value.is_null(), "hardware unavailable");
            secret(&env, value.into())
        })();
        if result.is_err() {
            // Keystore failure is returned as a failed slot. A pending Java
            // exception would bypass the caller's passphrase fallback.
            let _ = env.exception_clear();
        }
        result
    }
}
impl OsKeystore for AndroidStore<'_, '_> {
    fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
        Ok(self.invoke("wrapKey", key)?.to_vec())
    }
    fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
        let bytes = self.invoke("unwrapKey", handle)?;
        Ok(LocalVaultKey::from_bytes(Zeroizing::new(
            bytes.as_slice().try_into()?,
        )))
    }
}

status!(Java_dev_syncclip_Native_syncOnce(env,ms:jint) sync::once(ms, Some(&AndroidStore(RefCell::new(&mut env)))));
status!(Java_dev_syncclip_Native_lockVault(env) vault::lock());
status!(Java_dev_syncclip_Native_unlockVault(env,pass:JByteArray<'_>) vault::unlock(&secret(&env,pass)?, &AndroidStore(RefCell::new(&mut env))));
status!(Java_dev_syncclip_Native_pairVault(env,uri:JString<'_>,create:jboolean,admin:JString<'_>,pass:JByteArray<'_>,remember:jboolean) {
    let pass = secret(&env, pass)?;
    let uri = string(&mut env,uri)?;
    let admin = string(&mut env,admin)?;
    let os = AndroidStore(RefCell::new(&mut env));
    vault::pair(&uri,create!=0,&admin,&pass,(remember!=0).then_some(&os))
});
status!(Java_dev_syncclip_Native_changePassphrase(env,current:JByteArray<'_>,next:JByteArray<'_>) {
    let old = secret(&env,current)?;
    let new = secret(&env,next)?;
    active()?.change_pass(&old, &new)
});
status!(Java_dev_syncclip_Native_setKeystore(env,enabled:jboolean,pass:JByteArray<'_>) {
    let pass = secret(&env,pass)?;
    active()?.hardware(enabled!=0,&pass,&AndroidStore(RefCell::new(&mut env)))
});
status!(Java_dev_syncclip_Native_recoverVault(env,code:JByteArray<'_>) {
    let code = secret(&env,code)?;
    active()?.vault_edit(vault::Edit::Recover(&code))
});
status!(Java_dev_syncclip_Native_registerPushToken(env,token:JString<'_>,fid:JString<'_>) {
    let token = string(&mut env,token)?;
    let fid = string(&mut env,fid)?;
    ensure!(!token.is_empty(), "empty token");
    sync::push(Some(sc_model::PushRegistration {token, fid:(!fid.is_empty()).then_some(fid)}))
});
status!(Java_dev_syncclip_Native_unregisterPushToken(env) sync::push(None));

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_recoveryCode(
    env: JNIEnv<'_>,
    _: JClass<'_>,
) -> jbyteArray {
    guarded(|| {
        Ok(env
            .byte_array_from_slice(active()?.recovery_code()?.as_bytes())?
            .into_raw())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_imageBytes(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    id: JString<'_>,
) -> jbyteArray {
    guarded(|| {
        let data = image_bytes(&string(&mut env, id)?)?;
        Ok(env.byte_array_from_slice(&data)?.into_raw())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_status(env: JNIEnv<'_>, _: JClass<'_>) -> jstring {
    guarded(|| Ok(env.new_string(ui::status()?)?.into_raw()))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_parseInvitation(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    uri: JString<'_>,
    ep: JString<'_>,
) -> jstring {
    guarded(|| {
        let result = ui::invitation(&string(&mut env, uri)?, &string(&mut env, ep)?)?;
        Ok(env.new_string(result)?.into_raw())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_control(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    json: JString<'_>,
) -> jstring {
    guarded(|| {
        let result = ui::control(&string(&mut env, json)?)?;
        Ok(env.new_string(result)?.into_raw())
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_imageShare(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    id: JString<'_>,
) -> jstring {
    guarded(|| {
        let info = media::image_share(&string(&mut env, id)?)?;
        Ok(env.new_string(info)?.into_raw())
    })
}

status!(Java_dev_syncclip_Native_notifyClipboardChanged(env) notify_clipboard_changed());
status!(Java_dev_syncclip_Native_onEnvironmentChanged(env,net:jboolean,metered:jboolean,screen:jboolean,saver:jboolean)
    sync::environment(sync::EnvState{net_available:net!=0,metered:metered!=0,screen_on:screen!=0,battery_saver:saver!=0}));
status!(Java_dev_syncclip_Native_submitClipboardFd(env,fd:jint,mime:JString<'_>,name:JString<'_>)
    submit_provider(abi::take_file(fd)?,string(&mut env,mime)?,string(&mut env,name)?,sc_core::CaptureOrigin::Clipboard));
status!(Java_dev_syncclip_Native_submitScreenshotFd(env,fd:jint,mime:JString<'_>,name:JString<'_>)
    submit_provider(abi::take_file(fd)?,string(&mut env,mime)?,string(&mut env,name)?,sc_core::CaptureOrigin::Screenshot));
status!(Java_dev_syncclip_Native_submitOtp(env,code:JString<'_>) submit_otp(string(&mut env,code)?));
status!(Java_dev_syncclip_Native_exportBlobToFd(env,item:JString<'_>,fd:jint)
    media::export_blob_to_fd(abi::take_file(fd)?,&string(&mut env,item)?));
status!(Java_dev_syncclip_Native_cancelMediaFetch(env,id:jlong) fetch::cancel(id));

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_waitRemoteWrite(
    env: JNIEnv<'_>,
    _: JClass<'_>,
) -> jstring {
    guarded(|| Ok(env.new_string(wait_remote_write()?)?.into_raw()))
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_waitRevision(
    _: JNIEnv<'_>,
    _: JClass<'_>,
    after: jlong,
    ms: jint,
) -> jlong {
    abi::sc_android_wait_revision(after, ms)
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_startMediaFetch(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    item: JString<'_>,
) -> jlong {
    guarded(|| fetch::start(&string(&mut env, item)?))
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_syncclip_Native_waitMediaFetch(
    env: JNIEnv<'_>,
    _: JClass<'_>,
    id: jlong,
    ms: jint,
) -> jstring {
    guarded(|| Ok(env.new_string(fetch::wait(id, ms)?)?.into_raw()))
}
