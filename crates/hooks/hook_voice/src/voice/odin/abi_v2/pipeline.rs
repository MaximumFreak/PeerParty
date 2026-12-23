//! Audio pipeline effect exports for ODIN Voice 2.x.

use std::ffi::c_void;

use super::super::x64::{active, real};
use super::STATE;
use super::types::{
    EffectEntry, EffectKind, OdinApmConfig, OdinCustomEffectCallback, OdinEffectType, OdinError,
    OdinPipeline, OdinVadConfig, OdinViConfig, err,
};

fn insert_effect(
    pipeline: *const OdinPipeline,
    index: u32,
    kind: EffectKind,
    out_effect_id: *mut u32,
) -> OdinError {
    if pipeline.is_null() || out_effect_id.is_null() {
        return err(OdinError::ArgumentNull, "pipeline or out_effect_id is null");
    }
    // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
    let pid = unsafe { (*pipeline).id };
    let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
    let Some(pipe) = s.pipelines.get_mut(&pid) else {
        return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
    };
    let idx = index as usize;
    if idx > pipe.effects.len() {
        return err(OdinError::ArgumentOutOfBounds, "effect index out of bounds");
    }
    let eid = pipe.next_effect_id;
    pipe.next_effect_id = pipe.next_effect_id.wrapping_add(1).max(1);
    pipe.effects.insert(idx, EffectEntry { id: eid, kind });
    // SAFETY: `out_effect_id` was checked non-null and is caller-allocated for a `u32`.
    unsafe { out_effect_id.write(eid) };
    OdinError::Success
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_insert_vad_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_vad_effect, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, index, out_effect_id);
            return OdinError::InitializationFailed;
        }
        insert_effect(pipeline, index, EffectKind::Vad(OdinVadConfig::default()), out_effect_id)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_get_vad_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_config: *mut OdinVadConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_vad_config, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinVadConfig) -> OdinError, pipeline, effect_id, out_config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_config is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Vad(cfg) => {
                // SAFETY: `out_config` was checked non-null and is caller-allocated for `OdinVadConfig`.
                unsafe { out_config.write(cfg) };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VAD"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_set_vad_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        config: *const OdinVadConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_set_vad_config, unsafe extern "C" fn(*const OdinPipeline, u32, *const OdinVadConfig) -> OdinError, pipeline, effect_id, config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or config is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter_mut().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match &mut eff.kind {
            EffectKind::Vad(cfg) => {
                // SAFETY: `config` was checked non-null and points to a valid `OdinVadConfig`.
                *cfg = unsafe { *config };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VAD"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_insert_apm_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        playback_sample_rate: u32,
        playback_stereo: bool,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_apm_effect, unsafe extern "C" fn(*const OdinPipeline, u32, u32, bool, *mut u32) -> OdinError, pipeline, index, playback_sample_rate, playback_stereo, out_effect_id);
            return OdinError::InitializationFailed;
        }
        let _ = (playback_sample_rate, playback_stereo);
        insert_effect(pipeline, index, EffectKind::Apm(OdinApmConfig::default()), out_effect_id)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_get_apm_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_config: *mut OdinApmConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_apm_config, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinApmConfig) -> OdinError, pipeline, effect_id, out_config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_config is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Apm(cfg) => {
                // SAFETY: `out_config` was checked non-null and is caller-allocated for `OdinApmConfig`.
                unsafe { out_config.write(cfg) };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not APM"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_set_apm_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        config: *const OdinApmConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_set_apm_config, unsafe extern "C" fn(*const OdinPipeline, u32, *const OdinApmConfig) -> OdinError, pipeline, effect_id, config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or config is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter_mut().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match &mut eff.kind {
            EffectKind::Apm(cfg) => {
                // SAFETY: `config` was checked non-null and points to a valid `OdinApmConfig`.
                *cfg = unsafe { *config };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not APM"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_update_apm_playback(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        samples: *const f32,
        samples_count: u32,
        delay_ms: u64,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_update_apm_playback, unsafe extern "C" fn(*const OdinPipeline, u32, *const f32, u32, u64) -> OdinError, pipeline, effect_id, samples, samples_count, delay_ms);
            return OdinError::InitializationFailed;
        }
        let _ = (samples, samples_count, delay_ms);
        if pipeline.is_null() {
            return err(OdinError::ArgumentNull, "pipeline is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Apm(_) => OdinError::Success,
            _ => err(OdinError::InvalidEffect, "effect is not APM"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_insert_vi_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_vi_effect, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, index, out_effect_id);
            return OdinError::InitializationFailed;
        }
        insert_effect(pipeline, index, EffectKind::Vi(OdinViConfig::default()), out_effect_id)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_get_vi_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_config: *mut OdinViConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_vi_config, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinViConfig) -> OdinError, pipeline, effect_id, out_config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_config is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Vi(cfg) => {
                // SAFETY: `out_config` was checked non-null and is caller-allocated for `OdinViConfig`.
                unsafe { out_config.write(cfg) };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VI"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_set_vi_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        config: *const OdinViConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_set_vi_config, unsafe extern "C" fn(*const OdinPipeline, u32, *const OdinViConfig) -> OdinError, pipeline, effect_id, config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or config is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter_mut().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match &mut eff.kind {
            EffectKind::Vi(cfg) => {
                // SAFETY: `config` was checked non-null and points to a valid `OdinViConfig`.
                *cfg = unsafe { *config };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VI"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_insert_custom_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        callback: Option<OdinCustomEffectCallback>,
        user_data: *const c_void,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_custom_effect, unsafe extern "C" fn(*const OdinPipeline, u32, Option<OdinCustomEffectCallback>, *const c_void, *mut u32) -> OdinError, pipeline, index, callback, user_data, out_effect_id);
            return OdinError::InitializationFailed;
        }
        let Some(cb) = callback else {
            return err(OdinError::ArgumentNull, "callback is null");
        };
        insert_effect(
            pipeline,
            index,
            EffectKind::Custom {
                callback: cb,
                user_data: user_data as usize,
            },
            out_effect_id,
        )
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_get_effect_id(
        pipeline: *const OdinPipeline,
        index: u32,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_effect_id, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, index, out_effect_id);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_effect_id.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_effect_id is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.get(index as usize) else {
            return err(OdinError::ArgumentOutOfBounds, "effect index out of bounds");
        };
        // SAFETY: `out_effect_id` was checked non-null and is caller-allocated for a `u32`.
        unsafe { out_effect_id.write(eff.id) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_get_effect_index(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_index: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_effect_index, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, effect_id, out_index);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_index.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_index is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(idx) = pipe.effects.iter().position(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        // SAFETY: `out_index` was checked non-null and is caller-allocated for a `u32`.
        unsafe { out_index.write(idx as u32) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_get_effect_type(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_effect_type: *mut OdinEffectType,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_effect_type, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinEffectType) -> OdinError, pipeline, effect_id, out_effect_type);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_effect_type.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_effect_type is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        let ty = match eff.kind {
            EffectKind::Vad(_) => OdinEffectType::Vad,
            EffectKind::Apm(_) => OdinEffectType::Apm,
            EffectKind::Vi(_) => OdinEffectType::Vi,
            EffectKind::Custom { .. } => OdinEffectType::Custom,
        };
        // SAFETY: `out_effect_type` was checked non-null and is caller-allocated for `OdinEffectType`.
        unsafe { out_effect_type.write(ty) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_get_effect_count(pipeline: *const OdinPipeline) -> u32 {
        if !active() {
            fwd!(odin_pipeline_get_effect_count, unsafe extern "C" fn(*const OdinPipeline) -> u32, pipeline);
            return 0;
        }
        if pipeline.is_null() {
            return 0;
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.pipelines.get(&pid).map_or(0, |p| p.effects.len() as u32)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_move_effect(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        new_index: usize,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_move_effect, unsafe extern "C" fn(*const OdinPipeline, u32, usize) -> OdinError, pipeline, effect_id, new_index);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() {
            return err(OdinError::ArgumentNull, "pipeline is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(old_idx) = pipe.effects.iter().position(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        if new_index >= pipe.effects.len() {
            return err(OdinError::ArgumentOutOfBounds, "new_index out of bounds");
        }
        let entry = pipe.effects.remove(old_idx);
        pipe.effects.insert(new_index, entry);
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn odin_pipeline_remove_effect(pipeline: *const OdinPipeline, effect_id: u32) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_remove_effect, unsafe extern "C" fn(*const OdinPipeline, u32) -> OdinError, pipeline, effect_id);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() {
            return err(OdinError::ArgumentNull, "pipeline is null");
        }
        // SAFETY: `pipeline` was checked non-null and points to a valid `OdinPipeline` handle.
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(idx) = pipe.effects.iter().position(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        pipe.effects.remove(idx);
        OdinError::Success
    }
}
