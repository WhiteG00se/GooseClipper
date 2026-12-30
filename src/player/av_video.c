#include <math.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavfilter/avfilter.h>
#include <libavfilter/buffersink.h>
#include <libavfilter/buffersrc.h>
#include <libavformat/avformat.h>
#include <libavutil/display.h>
#include <libavutil/hwcontext.h>
#include <libavutil/log.h>
#include <libavutil/pixdesc.h>

#define AV_SHIM_EOF 0
#define AV_SHIM_FRAME 1
#define AV_SHIM_CANCELED 2
#define AV_SHIM_ERR -1

static atomic_int g_av_inited = 0;

void av_shim_init(void) {
    if (atomic_exchange(&g_av_inited, 1) == 0) {
        av_log_set_level(AV_LOG_QUIET);
    }
}

void av_shim_frame_free(AVFrame *frame) {
    if (frame) {
        av_frame_free(&frame);
    }
}

AVFrame *av_shim_frame_clone(const AVFrame *frame) {
    return frame ? av_frame_clone(frame) : NULL;
}

size_t av_shim_frame_bytes(const AVFrame *frame) {
    if (!frame) return 0;
    size_t total = 0;
    for (int i = 0; i < AV_NUM_DATA_POINTERS; i++) {
        if (frame->buf[i]) {
            total += frame->buf[i]->size;
        }
    }
    if (total == 0 && frame->width > 0 && frame->height > 0) {
        total = (size_t)frame->width * (size_t)frame->height * 2;
    }
    return total;
}

typedef struct AvVideo {
    AVFormatContext *fmt;
    AVCodecContext *dec;
    AVPacket *pkt;
    AVFrame *frame;
    AVFrame *sw_frame;
    AVFrame *held_hw;
    double held_pts;
    int has_held;
    int stream_idx;
    AVRational tb;
    double file_start;
    int rotation;
    int hflip;
    int use_hw;
    int hw_rejected;
    int draining;
    int eof;
} AvVideo;

static enum AVPixelFormat pick_d3d11(AVCodecContext *ctx, const enum AVPixelFormat *pix_fmts) {
    AvVideo *v = (AvVideo *)ctx->opaque;
    for (const enum AVPixelFormat *p = pix_fmts; *p != AV_PIX_FMT_NONE; p++) {
        if (*p == AV_PIX_FMT_D3D11) {
            return AV_PIX_FMT_D3D11;
        }
    }
    if (v) v->hw_rejected = 1;
    return AV_PIX_FMT_NONE;
}

static int codec_supports_d3d11(const AVCodec *codec) {
    for (int i = 0;; i++) {
        const AVCodecHWConfig *cfg = avcodec_get_hw_config(codec, i);
        if (!cfg) return 0;
        if (cfg->device_type == AV_HWDEVICE_TYPE_D3D11VA &&
            (cfg->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX)) {
            return 1;
        }
    }
}

static void read_display_transform(const AVStream *st, int *out_rot, int *out_hflip) {
    *out_rot = 0;
    *out_hflip = 0;
    const AVPacketSideData *sd = av_packet_side_data_get(
        st->codecpar->coded_side_data,
        st->codecpar->nb_coded_side_data,
        AV_PKT_DATA_DISPLAYMATRIX
    );
    if (!sd || sd->size < 9 * (size_t)sizeof(int32_t)) {
        return;
    }
    int32_t m[9];
    memcpy(m, sd->data, sizeof(m));
    double det = (double)m[0] * (double)m[4] - (double)m[1] * (double)m[3];
    if (det < 0.0) {
        *out_hflip = 1;
        m[0] = -m[0];
        m[3] = -m[3];
    }
    double theta = -av_display_rotation_get(m);
    if (isnan(theta)) return;
    theta = fmod(theta, 360.0);
    if (theta < 0.0) theta += 360.0;
    *out_rot = (int)llround(theta / 90.0) * 90 % 360;
}

static int open_video_codec(AvVideo *v, int try_hw) {
    AVStream *st = v->fmt->streams[v->stream_idx];
    const AVCodec *codec = NULL;
    if (try_hw && st->codecpar->codec_id == AV_CODEC_ID_AV1) {
        codec = avcodec_find_decoder_by_name("av1");
    }
    if (!codec) {
        codec = avcodec_find_decoder(st->codecpar->codec_id);
    }
    if (!codec) return -1;

    int can_hw = try_hw && codec_supports_d3d11(codec);
    if (!can_hw && try_hw && st->codecpar->codec_id == AV_CODEC_ID_AV1) {
        // Fall back to default software AV1 decoder (e.g. libdav1d) when HW isn't available.
        const AVCodec *sw = avcodec_find_decoder(st->codecpar->codec_id);
        if (sw) codec = sw;
    }

    AVCodecContext *dec = avcodec_alloc_context3(codec);
    if (!dec) return -1;
    if (avcodec_parameters_to_context(dec, st->codecpar) < 0) {
        avcodec_free_context(&dec);
        return -1;
    }
    dec->pkt_timebase = st->time_base;
    dec->opaque = v;

    int hw_ok = 0;
    if (can_hw) {
        if (av_hwdevice_ctx_create(&dec->hw_device_ctx, AV_HWDEVICE_TYPE_D3D11VA, NULL, NULL, 0) >= 0) {
            dec->get_format = pick_d3d11;
            hw_ok = 1;
        } else if (st->codecpar->codec_id == AV_CODEC_ID_AV1) {
            // Do not keep the hardware-only `av1` decoder when D3D11 device creation fails.
            avcodec_free_context(&dec);
            return open_video_codec(v, 0);
        }
    }
    if (!hw_ok) {
        dec->thread_count = 0;
    }

    if (avcodec_open2(dec, codec, NULL) < 0) {
        avcodec_free_context(&dec);
        return hw_ok ? open_video_codec(v, 0) : -1;
    }
    v->dec = dec;
    v->use_hw = hw_ok;
    v->hw_rejected = 0;
    return 0;
}

AvVideo *av_shim_video_open(const char *path, int stream_idx, int try_hw) {
    av_shim_init();
    AvVideo *v = calloc(1, sizeof(AvVideo));
    if (!v) return NULL;

    if (avformat_open_input(&v->fmt, path, NULL, NULL) < 0 ||
        avformat_find_stream_info(v->fmt, NULL) < 0 ||
        stream_idx < 0 || (unsigned)stream_idx >= v->fmt->nb_streams) {
        avformat_close_input(&v->fmt);
        free(v);
        return NULL;
    }
    v->stream_idx = stream_idx;
    for (unsigned i = 0; i < v->fmt->nb_streams; i++) {
        if ((int)i != stream_idx) {
            v->fmt->streams[i]->discard = AVDISCARD_ALL;
        }
    }

    AVStream *st = v->fmt->streams[stream_idx];
    v->tb = st->time_base;
    v->file_start = (v->fmt->start_time != AV_NOPTS_VALUE)
        ? (double)v->fmt->start_time / (double)AV_TIME_BASE
        : 0.0;
    read_display_transform(st, &v->rotation, &v->hflip);

    if (open_video_codec(v, try_hw) < 0) {
        avformat_close_input(&v->fmt);
        free(v);
        return NULL;
    }

    v->pkt = av_packet_alloc();
    v->frame = av_frame_alloc();
    v->sw_frame = av_frame_alloc();
    v->held_hw = av_frame_alloc();
    if (!v->pkt || !v->frame || !v->sw_frame || !v->held_hw) {
        av_packet_free(&v->pkt);
        av_frame_free(&v->frame);
        av_frame_free(&v->sw_frame);
        av_frame_free(&v->held_hw);
        avcodec_free_context(&v->dec);
        avformat_close_input(&v->fmt);
        free(v);
        return NULL;
    }
    return v;
}

void av_shim_video_free(AvVideo *v) {
    if (!v) return;
    av_packet_free(&v->pkt);
    av_frame_free(&v->frame);
    av_frame_free(&v->sw_frame);
    av_frame_free(&v->held_hw);
    avcodec_free_context(&v->dec);
    avformat_close_input(&v->fmt);
    free(v);
}

int av_shim_video_transform(const AvVideo *v) {
    if (!v) return 0;
    return v->rotation | (v->hflip ? 512 : 0);
}

int av_shim_video_is_hw(const AvVideo *v) {
    return v ? v->use_hw : 0;
}

void av_shim_video_set_discard(AvVideo *v, int nonref) {
    if (v && v->dec) {
        v->dec->skip_frame = nonref ? AVDISCARD_NONREF : AVDISCARD_DEFAULT;
    }
}

int av_shim_video_seek(AvVideo *v, double sec, int byte_zero) {
    if (!v) return AV_SHIM_ERR;
    av_frame_unref(v->held_hw);
    v->has_held = 0;

    if (byte_zero) {
        if (av_seek_frame(v->fmt, -1, 0, AVSEEK_FLAG_BYTE) < 0) {
            int64_t ts = (v->fmt->start_time != AV_NOPTS_VALUE) ? v->fmt->start_time : 0;
            if (avformat_seek_file(v->fmt, -1, INT64_MIN, ts, ts, 0) < 0) {
                return AV_SHIM_ERR;
            }
        }
    } else {
        double abs_sec = sec + v->file_start;
        double tb = av_q2d(v->tb);
        int64_t ts = (tb > 0.0) ? (int64_t)floor(abs_sec / tb) : 0;
        AVStream *st = v->fmt->streams[v->stream_idx];
        if (st->start_time != AV_NOPTS_VALUE && ts < st->start_time) {
            ts = st->start_time;
        }
        if (av_seek_frame(v->fmt, v->stream_idx, ts, AVSEEK_FLAG_BACKWARD) < 0 &&
            avformat_seek_file(v->fmt, v->stream_idx, INT64_MIN, ts, ts, 0) < 0) {
            return AV_SHIM_ERR;
        }
    }
    avcodec_flush_buffers(v->dec);
    v->draining = 0;
    v->eof = 0;
    return 0;
}

static int transfer_hw_frame(AvVideo *v, const AVFrame *src, AVFrame **out_frame) {
    av_frame_unref(v->sw_frame);
    if (av_hwframe_transfer_data(v->sw_frame, src, 0) < 0) return AV_SHIM_ERR;
    av_frame_copy_props(v->sw_frame, src);
    *out_frame = av_frame_clone(v->sw_frame);
    av_frame_unref(v->sw_frame);
    return *out_frame ? 1 : AV_SHIM_ERR;
}

int av_shim_video_take_held(AvVideo *v, double *out_pts, AVFrame **out_frame) {
    if (!v || !out_pts || !out_frame || !v->has_held) return 0;
    v->has_held = 0;
    *out_pts = v->held_pts;
    int ret = transfer_hw_frame(v, v->held_hw, out_frame);
    av_frame_unref(v->held_hw);
    return ret;
}

static int is_canceled(const _Atomic uint64_t *gen_ptr, uint64_t expected_gen) {
    return gen_ptr && atomic_load_explicit(gen_ptr, memory_order_relaxed) != expected_gen;
}

int av_shim_video_next(
    AvVideo *v,
    double min_transfer_pts,
    const _Atomic uint64_t *gen_ptr,
    uint64_t expected_gen,
    double *out_pts,
    AVFrame **out_frame
) {
    if (!v || !out_pts || !out_frame) return AV_SHIM_ERR;
    *out_frame = NULL;
    if (v->eof) return AV_SHIM_EOF;

    double tb = av_q2d(v->tb);
    int send_errors = 0;
    for (;;) {
        if (is_canceled(gen_ptr, expected_gen)) return AV_SHIM_CANCELED;
        int ret = avcodec_receive_frame(v->dec, v->frame);
        if (ret == 0) {
            int64_t pts = v->frame->best_effort_timestamp;
            double sec = (pts != AV_NOPTS_VALUE) ? (double)pts * tb - v->file_start : 0.0;
            *out_pts = sec;
            int want_cpu = (sec >= min_transfer_pts);
            if (v->frame->format == AV_PIX_FMT_D3D11) {
                if (want_cpu) {
                    av_frame_unref(v->held_hw);
                    v->has_held = 0;
                    int tr = transfer_hw_frame(v, v->frame, out_frame);
                    av_frame_unref(v->frame);
                    return tr == 1 ? AV_SHIM_FRAME : AV_SHIM_ERR;
                }
                av_frame_unref(v->held_hw);
                if (av_frame_ref(v->held_hw, v->frame) == 0) {
                    v->held_pts = sec;
                    v->has_held = 1;
                }
            } else if (want_cpu) {
                av_frame_unref(v->held_hw);
                v->has_held = 0;
                *out_frame = av_frame_clone(v->frame);
            }
            av_frame_unref(v->frame);
            return AV_SHIM_FRAME;
        }
        if (v->hw_rejected) return AV_SHIM_ERR;
        if (ret == AVERROR_EOF || (ret == AVERROR(EAGAIN) && v->draining)) {
            v->eof = 1;
            return AV_SHIM_EOF;
        }
        if (ret != AVERROR(EAGAIN)) return AV_SHIM_ERR;

        int read_ret = av_read_frame(v->fmt, v->pkt);
        if (read_ret < 0) {
            v->draining = 1;
            avcodec_send_packet(v->dec, NULL);
            continue;
        }
        if (v->pkt->stream_index == v->stream_idx) {
            int sret = avcodec_send_packet(v->dec, v->pkt);
            if (v->hw_rejected || (sret < 0 && sret != AVERROR(EAGAIN) && sret != AVERROR_EOF)) {
                av_packet_unref(v->pkt);
                if (v->hw_rejected || v->use_hw || ++send_errors >= 8) {
                    return AV_SHIM_ERR;
                }
                continue;
            }
        }
        av_packet_unref(v->pkt);
    }
}

typedef struct AvScaler {
    AVFilterGraph *graph;
    AVFilterContext *src;
    AVFilterContext *sink;
    AVFrame *out;
    int sw;
    int sh;
    int sfmt;
    int csp;
    int crange;
    int transform;
    int64_t seq;
    char filter_str[1024];
} AvScaler;

AvScaler *av_shim_scaler_new(void) {
    av_shim_init();
    AvScaler *s = calloc(1, sizeof(AvScaler));
    if (!s) return NULL;
    s->out = av_frame_alloc();
    if (!s->out) {
        free(s);
        return NULL;
    }
    return s;
}

void av_shim_scaler_free(AvScaler *s) {
    if (!s) return;
    avfilter_graph_free(&s->graph);
    av_frame_free(&s->out);
    free(s);
}

static int rebuild_scaler(AvScaler *s, const AVFrame *frame, int transform, const char *filter_str) {
    avfilter_graph_free(&s->graph);
    s->src = NULL;
    s->sink = NULL;

    AVFilterGraph *graph = avfilter_graph_alloc();
    if (!graph) return -1;

    char args[256];
    int sar_n = frame->sample_aspect_ratio.num > 0 ? frame->sample_aspect_ratio.num : 1;
    int sar_d = frame->sample_aspect_ratio.den > 0 ? frame->sample_aspect_ratio.den : 1;
    snprintf(
        args, sizeof(args),
        "video_size=%dx%d:pix_fmt=%d:time_base=1/1000:pixel_aspect=%d/%d",
        frame->width, frame->height, frame->format, sar_n, sar_d
    );

    const AVFilter *buffersrc = avfilter_get_by_name("buffer");
    const AVFilter *buffersink = avfilter_get_by_name("buffersink");
    AVFilterContext *src = NULL;
    AVFilterContext *sink = NULL;
    if (avfilter_graph_create_filter(&src, buffersrc, "in", args, NULL, graph) < 0 ||
        avfilter_graph_create_filter(&sink, buffersink, "out", NULL, NULL, graph) < 0) {
        avfilter_graph_free(&graph);
        return -1;
    }

    AVBufferSrcParameters *par = av_buffersrc_parameters_alloc();
    if (par) {
        par->format = frame->format;
        par->width = frame->width;
        par->height = frame->height;
        par->sample_aspect_ratio = (AVRational){sar_n, sar_d};
        par->color_space = frame->colorspace;
        par->color_range = frame->color_range;
        par->time_base = (AVRational){1, 1000};
        av_buffersrc_parameters_set(src, par);
        av_free(par);
    }

    int rot = transform & 511;
    int hflip = (transform & 512) != 0;
    const char *flip_str = hflip ? "hflip," : "";
    const char *rot_str = "";
    if (rot == 90) rot_str = "transpose=clock,";
    else if (rot == 180) rot_str = "hflip,vflip,";
    else if (rot == 270) rot_str = "transpose=cclock,";

    char full_filter[1200];
    snprintf(full_filter, sizeof(full_filter), "%s%s%s", flip_str, rot_str, filter_str);

    AVFilterInOut *outputs = avfilter_inout_alloc();
    AVFilterInOut *inputs = avfilter_inout_alloc();
    if (!outputs || !inputs) {
        avfilter_inout_free(&outputs);
        avfilter_inout_free(&inputs);
        avfilter_graph_free(&graph);
        return -1;
    }
    outputs->name = av_strdup("in");
    outputs->filter_ctx = src;
    outputs->pad_idx = 0;
    outputs->next = NULL;

    inputs->name = av_strdup("out");
    inputs->filter_ctx = sink;
    inputs->pad_idx = 0;
    inputs->next = NULL;

    int ret = avfilter_graph_parse_ptr(graph, full_filter, &inputs, &outputs, NULL);
    avfilter_inout_free(&inputs);
    avfilter_inout_free(&outputs);
    if (ret < 0 || avfilter_graph_config(graph, NULL) < 0) {
        avfilter_graph_free(&graph);
        return -1;
    }

    s->graph = graph;
    s->src = src;
    s->sink = sink;
    s->sw = frame->width;
    s->sh = frame->height;
    s->sfmt = frame->format;
    s->csp = (int)frame->colorspace;
    s->crange = (int)frame->color_range;
    s->transform = transform;
    s->seq = 0;
    snprintf(s->filter_str, sizeof(s->filter_str), "%s", filter_str);
    return 0;
}

int av_shim_scaler_convert(
    AvScaler *s,
    const AVFrame *frame,
    int transform,
    const char *filter_str,
    uint8_t *out_bgra,
    int out_w,
    int out_h
) {
    if (!s || !frame || !filter_str || !out_bgra || out_w <= 0 || out_h <= 0) {
        return AV_SHIM_ERR;
    }
    int same = s->graph &&
        s->sw == frame->width &&
        s->sh == frame->height &&
        s->sfmt == frame->format &&
        s->csp == (int)frame->colorspace &&
        s->crange == (int)frame->color_range &&
        s->transform == transform &&
        strcmp(s->filter_str, filter_str) == 0;
    if (!same && rebuild_scaler(s, frame, transform, filter_str) < 0) {
        return AV_SHIM_ERR;
    }

    AVFrame *in = av_frame_clone(frame);
    if (!in) return AV_SHIM_ERR;
    in->pts = s->seq++;
    int ret = av_buffersrc_add_frame_flags(s->src, in, AV_BUFFERSRC_FLAG_NO_CHECK_FORMAT);
    av_frame_free(&in);
    if (ret < 0) {
        avfilter_graph_free(&s->graph);
        return AV_SHIM_ERR;
    }

    av_frame_unref(s->out);
    ret = av_buffersink_get_frame(s->sink, s->out);
    if (ret < 0 || s->out->width != out_w || s->out->height != out_h || s->out->format != AV_PIX_FMT_BGRA) {
        av_frame_unref(s->out);
        return AV_SHIM_ERR;
    }

    int stride = out_w * 4;
    for (int y = 0; y < out_h; y++) {
        memcpy(out_bgra + (size_t)y * (size_t)stride, s->out->data[0] + (size_t)y * (size_t)s->out->linesize[0], (size_t)stride);
    }
    av_frame_unref(s->out);
    return 0;
}
