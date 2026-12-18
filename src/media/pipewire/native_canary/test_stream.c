/* No PipeWire connection: exercise the same chunk decoder as process(). */
#include "../native_stream.c"
#include <assert.h>

struct observed_capture {
    size_t calls;
    size_t frames;
    const float *payload;
};

static bool record_capture(void *state, const float *payload, size_t frames)
{
    struct observed_capture *observed = state;
    observed->calls++;
    observed->frames = frames;
    observed->payload = payload;
    return frames <= 32;
}

static void route_tests(void)
{
    struct route r = { .capture = 2, .playback = 3, .source = 101, .sink = 104 };
    struct native_owner owner = { .route = &r };
    for (unsigned id = 1; id <= 4; id++)
        r.objects[id] = (struct object){ .kind = NODE, .serial = 100 + id };
    for (unsigned i = 0; i < 4; i++) {
        unsigned from = i < 2 ? 1 : 3;
        unsigned port = 5 + 2 * i;
        int channel = 1 + i % 2;
        r.objects[port] = (struct object){
            .kind = PORT, .from = from, .direction = OUTPUT, .channel = channel };
        r.objects[port + 1] = (struct object){
            .kind = PORT, .from = from + 1, .direction = INPUT, .channel = channel };
        r.objects[13 + i] = (struct object){
            .kind = LINK, .from = from, .to = from + 1, .output = port, .input = port + 1 };
    }
    r.objects[13].input = 8; /* wrong lane */
    assert(!pin_route(&r));
    r.objects[13].input = 10; /* right lane, wrong node */
    assert(!pin_route(&r));
    r.objects[13].input = 6;
    assert(pin_route(&r));
    r.armed = true;
    global_removed(&owner, 13);
    /* Reusing the same ID with identical endpoints cannot clear a fault. */
    r.objects[13].serial++;
    assert(owner.error == -ESTALE && furami_native_arm(&owner) < 0);
    owner.error = 0;
    global_removed(&owner, 5);
    assert(owner.error == -ESTALE);
    owner.error = 0;
    global(&owner, 17, PW_PERM_R, PW_TYPE_INTERFACE_Link, 0, NULL);
    assert(owner.error == -EACCES);
    owner.error = 0;
    global(&owner, MAX_GLOBALS, PW_PERM_R, PW_TYPE_INTERFACE_Node, 0, NULL);
    assert(owner.error == -EPROTO);
    owner.error = 0;
    r.pending = true;
    r.requested = now_ms();
    done(&owner, PW_ID_CORE, r.seq); /* missing permissions reply */
    assert(owner.error == -EACCES);
    owner.error = 0;
    r.requested -= 500;
    check_view(&owner);
    assert(owner.error == -ETIMEDOUT);
    owner.error = 0;
    view_lost(&owner);
    assert(owner.error == -EACCES);
}

int main(void)
{
    route_tests();
    struct observed_capture observed = { 0 };
    struct native_owner owner = {
        .state = &observed,
        .callbacks.capture = record_capture,
    };
    float pcm[64 * PCM_CHANNELS] = { 0.5f };
    struct spa_chunk chunk = {
        .size = 32 * FRAME_BYTES,
        .flags = SPA_CHUNK_FLAG_EMPTY,
    };
    struct spa_data plane = { .chunk = &chunk, .maxsize = sizeof(pcm) };

    /* EMPTY has a duration but can have no initialized (or mapped) payload. */
    assert(capture_buffer(&owner, &plane) == 0);
    assert(observed.calls == 1 && observed.frames == 32 && observed.payload == NULL);

    /* Even non-null stale payload is never passed through. */
    plane.data = pcm;
    chunk.size = 33 * FRAME_BYTES;
    assert(capture_buffer(&owner, &plane) == -EMSGSIZE);
    assert(observed.calls == 2 && observed.frames == 33 && observed.payload == NULL);

    chunk.size = 0;
    assert(capture_buffer(&owner, &plane) == 0);
    chunk.size = 1;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    chunk.size = plane.maxsize + FRAME_BYTES;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    chunk.size = FRAME_BYTES;
    chunk.stride = 2 * FRAME_BYTES;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    chunk.stride = 0;
    chunk.flags |= SPA_CHUNK_FLAG_CORRUPTED;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    chunk.size = 0;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    assert(observed.calls == 2);

    /* A nonempty silent chunk needs metadata and capacity, not data. */
    chunk.flags = SPA_CHUNK_FLAG_EMPTY;
    chunk.size = FRAME_BYTES;
    plane.chunk = NULL;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    plane.chunk = &chunk;
    plane.maxsize = 0;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    plane.maxsize = sizeof(pcm);
    assert(observed.calls == 2);

    /* A normal chunk still requires aligned, contiguous, mapped frames. */
    chunk.flags = 0;
    chunk.offset = plane.maxsize + FRAME_BYTES; /* SPA modulo offset. */
    assert(capture_buffer(&owner, &plane) == 0);
    assert(observed.calls == 3 && observed.frames == 1);
    assert(observed.payload == pcm + PCM_CHANNELS);

    chunk.offset = plane.maxsize - FRAME_BYTES;
    chunk.size = 2 * FRAME_BYTES;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    chunk.offset = 1;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    chunk.offset = 0;
    chunk.stride = 2 * FRAME_BYTES;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    chunk.stride = 0;
    plane.data = NULL;
    assert(capture_buffer(&owner, &plane) == -EPROTO);
    assert(observed.calls == 3);
}
