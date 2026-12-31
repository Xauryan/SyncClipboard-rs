#![allow(unsafe_code, non_snake_case)]
use super::*;
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::{jboolean, jint, jstring},
};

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
status!(Java_dev_syncclip_Native_start(env) start());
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
