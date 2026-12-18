/* Private PipeWire/SPA ABI shim. No mixed graph, driver or group is created.
 * Do not enable RT_PROCESS: callbacks and destruction belong to one owner loop.
 */
#include <errno.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>

enum { PCM_RATE = 48000, PCM_CHANNELS = 2, FRAME_BYTES = PCM_CHANNELS * sizeof(float) };
_Static_assert(sizeof(float) == 4, "native PCM requires 32-bit float");

/* Library metadata only: no pw_init, context, remote or stream. */
const char *furami_pw_probe(void)
{
    const char *version = pw_get_library_version();
    if (!version || strnlen(version, 32) == 32 || !pw_check_library_version(1, 0, 0))
        return NULL;
    return version;
}

struct native_callbacks {
    bool (*capture)(void *state, const float *pcm, size_t frames);
    bool (*playback)(void *state, float *pcm, size_t frames);
};

struct native_stream {
    struct native_owner *owner;
    struct pw_stream *stream;
    struct spa_hook hook;
    bool capture;
    bool format_ready;
};

struct native_owner {
    struct pw_main_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct spa_hook core_hook;
    struct route *route;
    struct native_stream capture;
    struct native_stream playback;
    struct native_callbacks callbacks;
    void *state;
    int error;
};

static void fail(struct native_owner *owner, int error)
{
    if (owner->error == 0)
        owner->error = error;
}

/* A fixed helper can only consume a complete, readable graph. Global IDs
 * index a bounded table; removing a pinned object is terminal even if its
 * ID is immediately reused. All events and PCM run on the same main loop. */
enum { MAX_GLOBALS = 4096, REFRESH_MS = 100, REPLY_MS = 250 };
enum { INPUT = 1, OUTPUT };
struct object {
    enum { ABSENT, NODE, PORT, LINK } kind;
    uint64_t serial;
    uint32_t from, to, output, input;
    int direction, channel;
    bool pinned;
};

struct route {
    struct pw_registry *registry;
    struct pw_client *client;
    struct spa_hook registry_hook, proxy_hook, client_hook, client_proxy_hook;
    struct object objects[MAX_GLOBALS];
    uint64_t source, sink;
    uint32_t capture, playback;
    bool armed, pending, readable;
    int seq;
    int64_t verified, requested;
};

static uint64_t number(const char *s)
{
    uint64_t value = 0;
    if (!s || !*s)
        return UINT64_MAX;
    for (; *s; s++) {
        unsigned digit = (unsigned)(*s - '0');
        if (digit > 9 || value > (UINT64_MAX - digit) / 10)
            return UINT64_MAX;
        value = value * 10 + digit;
    }
    return value;
}

static uint32_t global_id(const struct spa_dict *props, const char *key)
{
    uint64_t id = number(spa_dict_lookup(props, key));
    return id < MAX_GLOBALS ? (uint32_t)id : SPA_ID_INVALID;
}

static bool touches(const struct route *r, const struct object *link)
{
    return link->from == r->capture || link->from == r->playback ||
           link->to == r->capture || link->to == r->playback;
}

static void global(void *data, uint32_t id, uint32_t permissions, const char *type,
                   uint32_t version, const struct spa_dict *props)
{
    struct native_owner *owner = data;
    struct route *r = owner->route;
    struct object obj = { 0 };
    (void)version;
    if (!type || id >= MAX_GLOBALS || r->objects[id].kind != ABSENT)
        return fail(owner, -EPROTO);
    if (!strcmp(type, PW_TYPE_INTERFACE_Node))
        obj.kind = NODE;
    else if (!strcmp(type, PW_TYPE_INTERFACE_Port))
        obj.kind = PORT;
    else if (!strcmp(type, PW_TYPE_INTERFACE_Link))
        obj.kind = LINK;
    else
        return;
    if (!props || !PW_PERM_IS_R(permissions))
        return fail(owner, -EACCES);
    obj.serial = number(spa_dict_lookup(props, PW_KEY_OBJECT_SERIAL));
    if (!obj.serial || obj.serial == UINT64_MAX)
        return fail(owner, -EPROTO);
    if (obj.kind == PORT) {
        obj.from = global_id(props, PW_KEY_NODE_ID);
        const char *dir = spa_dict_lookup(props, PW_KEY_PORT_DIRECTION);
        const char *ch = spa_dict_lookup(props, PW_KEY_AUDIO_CHANNEL);
        if (obj.from == SPA_ID_INVALID || !dir || (strcmp(dir, "in") && strcmp(dir, "out")))
            return fail(owner, -EPROTO);
        obj.direction = !strcmp(dir, "in") ? INPUT : OUTPUT;
        obj.channel = ch && !strcmp(ch, "FL") ? 1 : ch && !strcmp(ch, "FR") ? 2 : 0;
    } else if (obj.kind == LINK) {
        obj.from = global_id(props, PW_KEY_LINK_OUTPUT_NODE);
        obj.to = global_id(props, PW_KEY_LINK_INPUT_NODE);
        obj.output = global_id(props, PW_KEY_LINK_OUTPUT_PORT);
        obj.input = global_id(props, PW_KEY_LINK_INPUT_PORT);
        if (obj.from == SPA_ID_INVALID || obj.to == SPA_ID_INVALID ||
            obj.output == SPA_ID_INVALID || obj.input == SPA_ID_INVALID)
            return fail(owner, -EPROTO);
        if (r->armed && touches(r, &obj))
            return fail(owner, -EACCES);
    }
    r->objects[id] = obj;
}

static void global_removed(void *data, uint32_t id)
{
    struct native_owner *owner = data;
    struct route *r = owner->route;
    if (id >= MAX_GLOBALS || r->objects[id].pinned)
        return fail(owner, -ESTALE);
    r->objects[id] = (struct object){ 0 };
}

static const struct pw_registry_events registry_events = {
    PW_VERSION_REGISTRY_EVENTS, .global = global, .global_remove = global_removed,
};

static bool pin_route(struct route *r)
{
    unsigned channels = 0;
    if (!r->source || r->source == r->sink || !r->sink ||
        r->capture >= MAX_GLOBALS || r->playback >= MAX_GLOBALS ||
        r->capture == r->playback)
        return false;
    for (size_t i = 0; i < MAX_GLOBALS; i++) {
        struct object *link = &r->objects[i];
        if (link->kind != LINK || !touches(r, link))
            continue;
        struct object *from = &r->objects[link->from], *to = &r->objects[link->to];
        struct object *out = &r->objects[link->output], *in = &r->objects[link->input];
        if (from->kind != NODE || to->kind != NODE ||
            out->kind != PORT || in->kind != PORT ||
            out->from != link->from || in->from != link->to ||
            out->direction != OUTPUT || in->direction != INPUT ||
            !out->channel || out->channel != in->channel)
            return false;
        /* Low pair: capture FL/FR. High pair: playback FL/FR. */
        unsigned bit = out->channel;
        if (link->from == r->playback && to->serial == r->sink)
            bit <<= 2;
        else if (link->to != r->capture || from->serial != r->source)
            return false;
        if (channels & bit)
            return false;
        channels |= bit;
        link->pinned = from->pinned = to->pinned = out->pinned = in->pinned = true;
    }
    return channels == 15;
}

static void view_lost(void *data)
{
    fail(data, -EACCES);
}

static const struct pw_proxy_events proxy_events = {
    PW_VERSION_PROXY_EVENTS, .removed = view_lost,
};

static void permissions(void *data, uint32_t index, uint32_t count,
                        const struct pw_permission *entries)
{
    struct native_owner *owner = data;
    struct route *r = owner->route;
    /* Require one readable wildcard and no per-global exceptions. */
    if (!r->pending || r->readable || index || count != 1 || !entries ||
        entries[0].id != PW_ID_ANY || !PW_PERM_IS_R(entries[0].permissions))
        return fail(owner, -EACCES);
    r->readable = true;
}

static const struct pw_client_events client_events = {
    PW_VERSION_CLIENT_EVENTS, .permissions = permissions,
};

static int64_t now_ms(void)
{
    struct timespec ts;
    return clock_gettime(CLOCK_MONOTONIC, &ts) ? -1 : ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

/* Fence admission behind the registry and a fresh permission response.
 * Renew outside callbacks. Never allow a late reply to revive a stale view. */
static void check_view(struct native_owner *owner)
{
    struct route *r = owner->route;
    if (!r || !r->armed || owner->error)
        return;
    int64_t now = now_ms();
    if (now < 0 || (r->pending && now - r->requested >= REPLY_MS) ||
        (r->verified && now - r->verified >= REFRESH_MS + REPLY_MS))
        return fail(owner, -ETIMEDOUT);
    if (r->pending || (r->verified && now - r->verified < REFRESH_MS))
        return;
    r->requested = now;
    r->pending = true;
    r->readable = false;
    /* The range indexes sparse permission slots, not returned entries.
     * Reading just two slots misses e.g. a restriction on global 21. */
    if (pw_client_get_permissions(r->client, 0, UINT32_MAX) < 0 ||
        (r->seq = pw_core_sync(owner->core, PW_ID_CORE, 0)) < 0)
        fail(owner, -EACCES);
}

static void done(void *data, uint32_t id, int seq)
{
    struct native_owner *owner = data;
    struct route *r = owner->route;
    if (!r || !r->pending || id != PW_ID_CORE || seq != r->seq)
        return;
    check_view(owner);
    if (!r->readable)
        return fail(owner, -EACCES);
    r->pending = false;
    r->verified = r->requested;
}

int furami_native_arm(struct native_owner *owner)
{
    struct route *r = owner->route;
    if (!r || r->armed || owner->error)
        return -EACCES;
    r->capture = pw_stream_get_node_id(owner->capture.stream);
    r->playback = pw_stream_get_node_id(owner->playback.stream);
    if (!pin_route(r))
        fail(owner, -EACCES);
    r->armed = true;
    check_view(owner);
    return owner->error;
}

static void core_error(void *data, uint32_t id, int seq, int res, const char *message)
{
    (void)seq;
    (void)message;
    if (((struct native_owner *)data)->route || id == PW_ID_CORE || res == -EPIPE)
        fail(data, res < 0 ? res : -EIO);
}

static const struct pw_core_events core_events = {
    PW_VERSION_CORE_EVENTS,
    .error = core_error,
    .done = done,
};

static void state_changed(void *data, enum pw_stream_state old,
                          enum pw_stream_state state, const char *message)
{
    struct native_stream *endpoint = data;
    (void)message;
    if (state == PW_STREAM_STATE_ERROR ||
        (old >= PW_STREAM_STATE_CONNECTING && state == PW_STREAM_STATE_UNCONNECTED))
        fail(endpoint->owner, -EIO);
}

static void format_changed(void *data, uint32_t id, const struct spa_pod *param)
{
    struct native_stream *endpoint = data;
    struct spa_audio_info_raw raw = { 0 };
    if (id != SPA_PARAM_Format)
        return;

    endpoint->format_ready = false;
    if (!param)
        return; /* No negotiated format while unlinked. */

    if (spa_format_audio_raw_parse(param, &raw) < 0 ||
        raw.format != SPA_AUDIO_FORMAT_F32 || raw.rate != PCM_RATE ||
        raw.channels != PCM_CHANNELS || raw.position[0] != SPA_AUDIO_CHANNEL_FL ||
        raw.position[1] != SPA_AUDIO_CHANNEL_FR) {
        fail(endpoint->owner, -EPROTO);
        return;
    }
    endpoint->format_ready = true;
}

static int capture_buffer(struct native_owner *owner, const struct spa_data *plane)
{
    const struct spa_chunk *chunk = plane->chunk;
    if (!chunk || plane->maxsize == 0 || (chunk->flags & SPA_CHUNK_FLAG_CORRUPTED))
        return -EPROTO;
    if (chunk->size == 0)
        return 0;
    if (chunk->size > plane->maxsize || chunk->size % FRAME_BYTES ||
        (chunk->stride != FRAME_BYTES && chunk->stride != 0))
        return -EPROTO;

    size_t frames = chunk->size / FRAME_BYTES;
    if (chunk->flags & SPA_CHUNK_FLAG_EMPTY) {
        /* Only the duration is valid. Pass it through the same quantum
         * check and ring write as mapped PCM, without touching the payload.
         */
        return owner->callbacks.capture(owner->state, NULL, frames) ? 0 : -EMSGSIZE;
    }
    if (!plane->data)
        return -EPROTO;

    /* SPA offsets are modulo maxsize. Admit only complete, contiguous frames;
     * this mapped interleaved path does not gather wrapped or strided samples.
     */
    uint32_t offset = chunk->offset % plane->maxsize;
    const uint8_t *start = (const uint8_t *)plane->data + offset;
    if (chunk->size > plane->maxsize - offset || (uintptr_t)start % _Alignof(float))
        return -EPROTO;
    return owner->callbacks.capture(owner->state, (const float *)start, frames)
        ? 0 : -EMSGSIZE;
}

static int playback_buffer(struct native_owner *owner, struct pw_buffer *buffer,
                           struct spa_data *plane)
{
    uint64_t frames = buffer->requested;
    /* The adapter's requested PCM frame count can differ from either graph
     * quantum. A zero hint has no agreed duration; do not infer it from capacity.
     */
    if (frames == 0 || frames > plane->maxsize / FRAME_BYTES ||
        (uintptr_t)plane->data % _Alignof(float))
        return -EPROTO;
    if (!owner->callbacks.playback(owner->state, plane->data, frames))
        return -EMSGSIZE;

    plane->chunk->size = (uint32_t)(frames * FRAME_BYTES);
    plane->chunk->flags = 0;
    buffer->size = frames;
    return 0;
}

static void process(void *data)
{
    struct native_stream *endpoint = data;
    struct native_owner *owner = endpoint->owner;
    struct pw_buffer *buffer = pw_stream_dequeue_buffer(endpoint->stream);
    if (!buffer)
        return;

    struct spa_buffer *spa = buffer->buffer;
    struct spa_data *plane = spa && spa->n_datas == 1 ? spa->datas : NULL;
    if (!endpoint->capture) {
        /* Returning an error must not publish the prior contents. */
        buffer->size = 0;
        if (plane && plane->chunk) {
            plane->chunk->offset = 0;
            plane->chunk->size = 0;
            plane->chunk->stride = FRAME_BYTES;
            plane->chunk->flags = SPA_CHUNK_FLAG_EMPTY;
        }
    }
    struct route *r = owner->route;
    if (r && r->verified) {
        int64_t now = now_ms();
        if (now < 0 || now - r->verified >= REFRESH_MS + REPLY_MS ||
            (r->pending && now - r->requested >= REPLY_MS))
            fail(owner, -ETIMEDOUT);
    }
    if (!owner->error && (!r || !r->armed || r->verified)) {
        int result;
        if (!endpoint->format_ready || !plane)
            result = -EPROTO;
        else if (endpoint->capture)
            result = capture_buffer(owner, plane);
        else if (!plane->data || !plane->chunk || plane->maxsize == 0)
            result = -EPROTO;
        else
            result = playback_buffer(owner, buffer, plane);
        if (result < 0)
            fail(owner, result);
    }
    int result = pw_stream_queue_buffer(endpoint->stream, buffer);
    if (result < 0)
        fail(owner, result);
}

static const struct pw_stream_events stream_events = {
    PW_VERSION_STREAM_EVENTS,
    .state_changed = state_changed,
    .param_changed = format_changed,
    .process = process,
};

struct native_properties {
    const char *capture_media, *playback_media, *playback_target, *rate;
    bool fixed_playback;
};

static int start_stream(struct native_owner *owner, struct native_stream *endpoint,
                        const char *name, const char *application, const char *source_serial,
                        const struct native_properties *labels)
{
    endpoint->owner = owner;
    endpoint->capture = source_serial != NULL;
    const bool pinned = endpoint->capture || labels->fixed_playback;
    struct pw_properties *props = pw_properties_new(
        PW_KEY_NODE_NAME, name,
        PW_KEY_APP_NAME, application,
        PW_KEY_MEDIA_NAME, endpoint->capture ? labels->capture_media : labels->playback_media,
        PW_KEY_MEDIA_TYPE, "Audio",
        PW_KEY_MEDIA_CATEGORY, endpoint->capture ? "Capture" : "Playback",
        PW_KEY_NODE_AUTOCONNECT, "true",
        PW_KEY_TARGET_OBJECT, source_serial ? source_serial : labels->playback_target,
        "node.dont-fallback", "true",
        "node.linger", pinned ? "false" : "true",
        "state.restore-target", "false",
        "state.restore-props", "false",
        PW_KEY_NODE_PASSIVE, "false",
        NULL);
    if (!props)
        return -ENOMEM;

    /* A fixed destination is a serial, never a movable parking selector.
     * Only capture requests a graph rate. */
    if (pinned &&
        ((endpoint->capture && pw_properties_set(props, PW_KEY_NODE_RATE, labels->rate) < 0) ||
         pw_properties_set(props, PW_KEY_NODE_DONT_RECONNECT, "true") < 0 ||
         pw_properties_set(props, "node.dont-move", "true") < 0)) {
        pw_properties_free(props);
        return -ENOMEM;
    }
    endpoint->stream = pw_stream_new(owner->core, name, props);
    if (!endpoint->stream)
        return -(errno ? errno : ENOMEM);

    pw_stream_add_listener(endpoint->stream, &endpoint->hook, &stream_events, endpoint);
    struct spa_audio_info_raw format = {
        .format = SPA_AUDIO_FORMAT_F32, .rate = PCM_RATE, .channels = PCM_CHANNELS,
        .position = { SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR },
    };
    uint64_t pod[32];
    struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(pod, sizeof(pod));
    const struct spa_pod *params[] = {
        spa_format_audio_raw_build(&builder, SPA_PARAM_EnumFormat, &format),
    };
    return pw_stream_connect(endpoint->stream,
                             endpoint->capture ? PW_DIRECTION_INPUT : PW_DIRECTION_OUTPUT,
                             PW_ID_ANY, PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_AUTOCONNECT,
                             params, SPA_N_ELEMENTS(params));
}

static void stop_stream(struct native_stream *endpoint)
{
    if (!endpoint->stream)
        return;
    spa_hook_remove(&endpoint->hook);
    pw_stream_destroy(endpoint->stream);
}

void furami_native_close(struct native_owner *owner)
{
    stop_stream(&owner->playback);
    stop_stream(&owner->capture);
    if (owner->route) {
        struct route *r = owner->route;
        if (r->registry) {
            spa_hook_remove(&r->registry_hook);
            spa_hook_remove(&r->proxy_hook);
            pw_proxy_destroy((struct pw_proxy *)r->registry);
        }
        if (r->client) {
            spa_hook_remove(&r->client_proxy_hook);
            spa_hook_remove(&r->client_hook);
        }
        free(r);
        owner->route = NULL;
    }
    if (owner->core) {
        spa_hook_remove(&owner->core_hook);
        pw_core_disconnect(owner->core);
    }
    if (owner->context)
        pw_context_destroy(owner->context);
    if (owner->loop)
        pw_main_loop_destroy(owner->loop);
    free(owner);
    pw_deinit();
}

struct native_owner *furami_native_open(const char *remote, const char *application,
                                        const char *capture, const char *playback,
                                        const char *source_serial,
                                        const struct native_properties *labels,
                                        const struct native_callbacks *callbacks,
                                        void *state, int *error)
{
    /* The native protocol lets PIPEWIRE_REMOTE override remote.name. Never
     * silently use a different remote, and do not mutate the environment.
     */
    const char *override = getenv("PIPEWIRE_REMOTE");
    if (remote[0] == '\0' || (override && strcmp(override, remote) != 0)) {
        *error = -EINVAL;
        return NULL;
    }

    struct native_owner *owner = calloc(1, sizeof(*owner));
    if (!owner) {
        *error = -ENOMEM;
        return NULL;
    }
    pw_init(NULL, NULL);
    owner->state = state;
    owner->callbacks = *callbacks;
    *error = -ENOMEM;
    owner->loop = pw_main_loop_new(NULL);
    if (!owner->loop)
        goto failed;
    owner->context = pw_context_new(pw_main_loop_get_loop(owner->loop), NULL, 0);
    if (!owner->context)
        goto failed;
    struct pw_properties *core_props = pw_properties_new(PW_KEY_REMOTE_NAME, remote, NULL);
    if (!core_props)
        goto failed;
    owner->core = pw_context_connect(owner->context, core_props, 0);
    if (!owner->core) {
        *error = -(errno ? errno : EIO);
        goto failed;
    }
    pw_core_add_listener(owner->core, &owner->core_hook, &core_events, owner);

    if (labels->fixed_playback) {
        struct route *r = owner->route = calloc(1, sizeof(*r));
        if (!r)
            goto failed;
        *error = -EACCES;
        r->source = number(source_serial);
        r->sink = number(labels->playback_target);
        r->client = pw_core_get_client(owner->core);
        if (!r->client)
            goto failed;
        pw_proxy_add_listener((struct pw_proxy *)r->client, &r->client_proxy_hook, &proxy_events, owner);
        if (pw_client_add_listener(r->client, &r->client_hook, &client_events, owner) < 0)
            goto failed;
        r->registry = pw_core_get_registry(owner->core, PW_VERSION_REGISTRY, 0);
        if (!r->registry)
            goto failed;
        pw_proxy_add_listener((struct pw_proxy *)r->registry, &r->proxy_hook, &proxy_events, owner);
        if (pw_registry_add_listener(r->registry, &r->registry_hook, &registry_events, owner) < 0)
            goto failed;
    }

    *error = start_stream(owner, &owner->capture, capture, application, source_serial, labels);
    if (*error < 0)
        goto failed;
    *error = start_stream(owner, &owner->playback, playback, application, NULL, labels);
    if (*error < 0)
        goto failed;
    return owner;

failed:
    furami_native_close(owner);
    return NULL;
}

int furami_native_dispatch(struct native_owner *owner, int timeout_ms)
{
    check_view(owner);
    if (owner->error < 0)
        return owner->error;
    struct pw_loop *loop = pw_main_loop_get_loop(owner->loop);
    pw_loop_enter(loop);
    int status = pw_loop_iterate(loop, timeout_ms);
    pw_loop_leave(loop);
    if (status < 0 && status != -EINTR)
        fail(owner, status);
    return owner->error;
}
