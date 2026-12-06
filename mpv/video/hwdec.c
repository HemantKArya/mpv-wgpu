#include <assert.h>

#include <libavutil/hwcontext.h>

#include "config.h"
#include "hwdec.h"
#include "osdep/threads.h"
#include "common/msg.h"
#include "options/m_option.h"

struct mp_hwdec_devices {
    mp_mutex lock;

    struct mp_hwdec_ctx **hwctxs;
    int num_hwctxs;

    void (*load_api)(void *ctx,
                     struct hwdec_imgfmt_request *params);
    void *load_api_ctx;
};

struct mp_hwdec_devices *hwdec_devices_create(void)
{
    struct mp_hwdec_devices *devs = talloc_zero(NULL, struct mp_hwdec_devices);
    mp_mutex_init(&devs->lock);
    return devs;
}

void hwdec_devices_destroy(struct mp_hwdec_devices *devs)
{
    if (!devs)
        return;
    mp_assert(!devs->num_hwctxs); // must have been hwdec_devices_remove()ed
    mp_assert(!devs->load_api); // must have been unset
    mp_mutex_destroy(&devs->lock);
    talloc_free(devs);
}

struct mp_hwdec_ctx *hwdec_devices_get_by_imgfmt_and_type(struct mp_hwdec_devices *devs,
                                                          int hw_imgfmt,
                                                          enum AVHWDeviceType device_type)
{
    struct mp_hwdec_ctx *res = NULL;
    mp_mutex_lock(&devs->lock);
    for (int n = 0; n < devs->num_hwctxs; n++) {
        struct mp_hwdec_ctx *dev = devs->hwctxs[n];
        AVHWDeviceContext *hw_device_ctx =
            dev->av_device_ref ? (AVHWDeviceContext *)dev->av_device_ref->data : NULL;
        if (dev->hw_imgfmt == hw_imgfmt &&
            (!hw_device_ctx || hw_device_ctx->type == device_type)) {
            res = dev;
            break;
        }
    }
    mp_mutex_unlock(&devs->lock);
    return res;
}

struct mp_hwdec_ctx *hwdec_devices_get_first(struct mp_hwdec_devices *devs)
{
    return hwdec_devices_get_n(devs, 0);
}

struct mp_hwdec_ctx *hwdec_devices_get_n(struct mp_hwdec_devices *devs, int n)
{
    mp_mutex_lock(&devs->lock);
    struct mp_hwdec_ctx *res = n < devs->num_hwctxs ? devs->hwctxs[n] : NULL;
    mp_mutex_unlock(&devs->lock);
    return res;
}

void hwdec_devices_add(struct mp_hwdec_devices *devs, struct mp_hwdec_ctx *ctx)
{
    mp_mutex_lock(&devs->lock);
    MP_TARRAY_APPEND(devs, devs->hwctxs, devs->num_hwctxs, ctx);
    mp_mutex_unlock(&devs->lock);
}

void hwdec_devices_remove(struct mp_hwdec_devices *devs, struct mp_hwdec_ctx *ctx)
{
    mp_mutex_lock(&devs->lock);
    for (int n = 0; n < devs->num_hwctxs; n++) {
        if (devs->hwctxs[n] == ctx) {
            MP_TARRAY_REMOVE_AT(devs->hwctxs, devs->num_hwctxs, n);
            break;
        }
    }
    mp_mutex_unlock(&devs->lock);
}

void hwdec_devices_set_loader(struct mp_hwdec_devices *devs,
    void (*load_api)(void *ctx, struct hwdec_imgfmt_request *params),
    void *load_api_ctx)
{
    devs->load_api = load_api;
    devs->load_api_ctx = load_api_ctx;
}

void hwdec_devices_request_for_img_fmt(struct mp_hwdec_devices *devs,
                                       struct hwdec_imgfmt_request *params)
{
    if (devs->load_api)
        devs->load_api(devs->load_api_ctx, params);
}

char *hwdec_devices_get_names(struct mp_hwdec_devices *devs)
{
    char *res = NULL;
    mp_mutex_lock(&devs->lock);
    for (int n = 0; n < devs->num_hwctxs; n++) {
        if (res)
            ta_xstrdup_append(&res, ",");
        ta_xstrdup_append(&res, devs->hwctxs[n]->driver_name);
    }
    mp_mutex_unlock(&devs->lock);
    return res;
}

static const struct hwcontext_fns *const hwcontext_fns[] = {
#if HAVE_CUDA_HWACCEL
    &hwcontext_fns_cuda,
#endif
#if HAVE_D3D_HWACCEL
    &hwcontext_fns_d3d11,
#endif
#if HAVE_D3D9_HWACCEL
    &hwcontext_fns_dxva2,
#endif
    NULL,
};

const struct hwcontext_fns *hwdec_get_hwcontext_fns(int av_hwdevice_type)
{
    for (int n = 0; hwcontext_fns[n]; n++) {
        if (hwcontext_fns[n]->av_hwdevice_type == av_hwdevice_type)
            return hwcontext_fns[n];
    }
    return NULL;
}

struct hwdec_name_map {
    const char *name;
    int imgfmt;
    enum AVHWDeviceType device_type;
};

static const struct hwdec_name_map hwdec_name_table[] = {
    {"vaapi",        IMGFMT_VAAPI,        AV_HWDEVICE_TYPE_VAAPI},
    {"drmprime",     IMGFMT_DRMPRIME,     AV_HWDEVICE_TYPE_DRM},
    {"cuda",         IMGFMT_CUDA,         AV_HWDEVICE_TYPE_CUDA},
    {"d3d11va",      IMGFMT_D3D11,        AV_HWDEVICE_TYPE_D3D11VA},
    {"dxva2",        IMGFMT_DXVA2,        AV_HWDEVICE_TYPE_DXVA2},
    {"videotoolbox", IMGFMT_VIDEOTOOLBOX, AV_HWDEVICE_TYPE_VIDEOTOOLBOX},
    {"vulkan",       IMGFMT_VULKAN,       AV_HWDEVICE_TYPE_VULKAN},
    {"mediacodec",   IMGFMT_MEDIACODEC,   AV_HWDEVICE_TYPE_MEDIACODEC},
    {0}
};

int mp_hwdec_validate_drivers_only_opt(struct mp_log *log, const struct m_option *opt,
                                       struct bstr name, const char **value)
{
    struct bstr param = bstr0(*value);
    if (bstr_equals0(param, "") || bstr_equals0(param, "no"))
        return 1;
    for (int i = 0; hwdec_name_table[i].name; i++) {
        if (bstr_equals0(param, hwdec_name_table[i].name))
            return 1;
    }
    mp_err(log, "Unknown hwdec driver: '%.*s'\n", BSTR_P(param));
    return M_OPT_INVALID;
}

int mp_hwdec_driver_get_imgfmt_for_name(const char *name)
{
    if (!name)
        return IMGFMT_NONE;
    for (int i = 0; hwdec_name_table[i].name; i++) {
        if (strcmp(name, hwdec_name_table[i].name) == 0)
            return hwdec_name_table[i].imgfmt;
    }
    return IMGFMT_NONE;
}

enum AVHWDeviceType mp_hwdec_driver_get_device_type_for_name(const char *name)
{
    if (!name)
        return AV_HWDEVICE_TYPE_NONE;
    for (int i = 0; hwdec_name_table[i].name; i++) {
        if (strcmp(name, hwdec_name_table[i].name) == 0)
            return hwdec_name_table[i].device_type;
    }
    return AV_HWDEVICE_TYPE_NONE;
}
