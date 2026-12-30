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
#include <libavutil/channel_layout.h>
#include <libavutil/samplefmt.h>

#define AV_SHIM_EOF 0
#define AV_SHIM_ERR -1
#define AV_SHIM_CANCELED -2

extern void av_shim_init(void);

typedef struct AvAudio {
    AVFormatContext *fmt;
    AVCodecContext *dec;
    AVPacket *pkt;
    AVFrame *frame;
    AVFrame *filt;
    AVFilterGraph *graph;
    AVFilterContext *src;
    AVFilterContext *sink;
    int stream_idx;
    int seek_idx;
    AVRational tb;
    double file_start;
    double trim_start;
    int64_t next_sample_pts;
    int draining_dec;
    int draining_graph;
    int eof;
    float *stash;
    int stash_cap;
    int stash_len;
    int stash_pos;
} AvAudio;

AvAudio *av_shim_audio_open(const char *path, int stream_idx) {
    av_shim_init();
    AvAudio *a = calloc(1, sizeof(AvAudio));
    if (!a) return NULL;

    if (avformat_open_input(&a->fmt, path, NULL, NULL) < 0 ||
        avformat_find_stream_info(a->fmt, NULL) < 0 ||
        stream_idx < 0 || (unsigned)stream_idx >= a->fmt->nb_streams) {
        avformat_close_input(&a->fmt);
        free(a);
        return NULL;
    }
    a->stream_idx = stream_idx;
    a->seek_idx = av_find_best_stream(a->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    for (unsigned i = 0; i < a->fmt->nb_streams; i++) {
        if ((int)i != stream_idx) {
            a->fmt->streams[i]->discard = AVDISCARD_ALL;
        }
    }

    AVStream *st = a->fmt->streams[stream_idx];
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec) {
        avformat_close_input(&a->fmt);
        free(a);
        return NULL;
    }
    a->dec = avcodec_alloc_context3(codec);
    if (!a->dec || avcodec_parameters_to_context(a->dec, st->codecpar) < 0 ||
        avcodec_open2(a->dec, codec, NULL) < 0) {
        avcodec_free_context(&a->dec);
        avformat_close_input(&a->fmt);
        free(a);
        return NULL;
    }
    a->dec->pkt_timebase = st->time_base;
    a->tb = st->time_base;
    a->file_start = (a->fmt->start_time != AV_NOPTS_VALUE)
        ? (double)a->fmt->start_time / (double)AV_TIME_BASE
        : 0.0;
    a->pkt = av_packet_alloc();
    a->frame = av_frame_alloc();
    a->filt = av_frame_alloc();
    if (!a->pkt || !a->frame || !a->filt) {
        av_packet_free(&a->pkt);
        av_frame_free(&a->frame);
        av_frame_free(&a->filt);
        avcodec_free_context(&a->dec);
        avformat_close_input(&a->fmt);
        free(a);
        return NULL;
    }
    return a;
}

void av_shim_audio_free(AvAudio *a) {
    if (!a) return;
    avfilter_graph_free(&a->graph);
    av_packet_free(&a->pkt);
    av_frame_free(&a->frame);
    av_frame_free(&a->filt);
    avcodec_free_context(&a->dec);
    avformat_close_input(&a->fmt);
    free(a->stash);
    free(a);
}

static int build_audio_graph(AvAudio *a, double speed) {
    avfilter_graph_free(&a->graph);
    a->src = NULL;
    a->sink = NULL;

    AVFilterGraph *graph = avfilter_graph_alloc();
    if (!graph) return -1;

    AVChannelLayout layout = {0};
    if (a->dec->ch_layout.order == AV_CHANNEL_ORDER_UNSPEC && a->dec->ch_layout.nb_channels > 0) {
        av_channel_layout_default(&layout, a->dec->ch_layout.nb_channels);
    } else {
        av_channel_layout_copy(&layout, &a->dec->ch_layout);
    }
    char ch_str[64];
    av_channel_layout_describe(&layout, ch_str, sizeof(ch_str));
    av_channel_layout_uninit(&layout);

    const char *fmt_name = av_get_sample_fmt_name(a->dec->sample_fmt);
    if (!fmt_name) fmt_name = "fltp";

    char src_args[256];
    snprintf(
        src_args, sizeof(src_args),
        "time_base=1/%d:sample_rate=%d:sample_fmt=%s:channel_layout=%s",
        a->dec->sample_rate, a->dec->sample_rate, fmt_name, ch_str
    );

    const AVFilter *abuffer = avfilter_get_by_name("abuffer");
    const AVFilter *abuffersink = avfilter_get_by_name("abuffersink");
    AVFilterContext *src = NULL;
    AVFilterContext *sink = NULL;
    if (avfilter_graph_create_filter(&src, abuffer, "in", src_args, NULL, graph) < 0 ||
        avfilter_graph_create_filter(&sink, abuffersink, "out", NULL, NULL, graph) < 0) {
        avfilter_graph_free(&graph);
        return -1;
    }

    char tempo[256] = "";
    double s = speed > 0.01 ? speed : 1.0;
    while (s < 0.5) {
        strncat(tempo, "atempo=0.5,", sizeof(tempo) - strlen(tempo) - 1);
        s /= 0.5;
    }
    while (s > 2.0) {
        strncat(tempo, "atempo=2.0,", sizeof(tempo) - strlen(tempo) - 1);
        s /= 2.0;
    }
    if (fabs(s - 1.0) > 1e-4) {
        char part[64];
        snprintf(part, sizeof(part), "atempo=%.6f,", s);
        strncat(tempo, part, sizeof(tempo) - strlen(tempo) - 1);
    }

    char spec[512];
    snprintf(
        spec, sizeof(spec),
        "atrim=start=0,aresample=48000:async=1:first_pts=0,%saformat=sample_fmts=flt:channel_layouts=stereo",
        tempo
    );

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

    int ret = avfilter_graph_parse_ptr(graph, spec, &inputs, &outputs, NULL);
    avfilter_inout_free(&inputs);
    avfilter_inout_free(&outputs);
    if (ret < 0 || avfilter_graph_config(graph, NULL) < 0) {
        avfilter_graph_free(&graph);
        return -1;
    }

    a->graph = graph;
    a->src = src;
    a->sink = sink;
    return 0;
}

int av_shim_audio_seek(AvAudio *a, double sec, double speed) {
    if (!a) return AV_SHIM_ERR;
    double seek_sec = sec > 0.15 ? sec - 0.15 : 0.0;
    double abs_sec = seek_sec + a->file_start;
    int seek_ret = -1;
    if (a->seek_idx >= 0) {
        // Use the video stream's cue index directly (e.g. MKV cues only index video).
        AVStream *vst = a->fmt->streams[a->seek_idx];
        double vtb = av_q2d(vst->time_base);
        int64_t vts = (vtb > 0.0) ? (int64_t)floor(abs_sec / vtb) : 0;
        if (vst->start_time != AV_NOPTS_VALUE && vts < vst->start_time) {
            vts = vst->start_time;
        }
        seek_ret = av_seek_frame(a->fmt, a->seek_idx, vts, AVSEEK_FLAG_BACKWARD);
    }
    if (seek_ret < 0) {
        int64_t ts_us = (int64_t)llround(abs_sec * (double)AV_TIME_BASE);
        if (a->fmt->start_time != AV_NOPTS_VALUE && ts_us < a->fmt->start_time) {
            ts_us = a->fmt->start_time;
        }
        seek_ret = av_seek_frame(a->fmt, -1, ts_us, AVSEEK_FLAG_BACKWARD);
        if (seek_ret < 0) {
            seek_ret = avformat_seek_file(a->fmt, -1, INT64_MIN, ts_us, ts_us, 0);
        }
    }
    if (seek_ret < 0) {
        return AV_SHIM_ERR;
    }
    avcodec_flush_buffers(a->dec);
    a->trim_start = sec;
    a->next_sample_pts = INT64_MIN;
    a->draining_dec = 0;
    a->draining_graph = 0;
    a->eof = 0;
    a->stash_len = 0;
    a->stash_pos = 0;
    return build_audio_graph(a, speed);
}

static int is_canceled(const _Atomic uint64_t *gen_ptr, uint64_t expected_gen) {
    return gen_ptr && atomic_load_explicit(gen_ptr, memory_order_relaxed) != expected_gen;
}

int av_shim_audio_read(
    AvAudio *a,
    float *out_stereo,
    int max_frames,
    const _Atomic uint64_t *gen_ptr,
    uint64_t expected_gen
) {
    if (!a || !a->graph || !out_stereo || max_frames <= 0) return AV_SHIM_ERR;
    int written = 0;

    while (written < max_frames) {
        if (is_canceled(gen_ptr, expected_gen)) {
            return AV_SHIM_CANCELED;
        }
        int avail = a->stash_len - a->stash_pos;
        if (avail > 0) {
            int take = avail < (max_frames - written) ? avail : (max_frames - written);
            memcpy(
                out_stereo + (size_t)written * 2,
                a->stash + (size_t)a->stash_pos * 2,
                (size_t)take * 2 * sizeof(float)
            );
            a->stash_pos += take;
            written += take;
            continue;
        }
        if (a->eof) break;

        av_frame_unref(a->filt);
        int gret = av_buffersink_get_frame(a->sink, a->filt);
        if (gret == 0) {
            int n = a->filt->nb_samples;
            if (n > 0) {
                if (n > a->stash_cap) {
                    float *grown = realloc(a->stash, (size_t)n * 2 * sizeof(float));
                    if (!grown) return AV_SHIM_ERR;
                    a->stash = grown;
                    a->stash_cap = n;
                }
                memcpy(a->stash, a->filt->data[0], (size_t)n * 2 * sizeof(float));
                a->stash_len = n;
                a->stash_pos = 0;
            }
            av_frame_unref(a->filt);
            continue;
        }
        if (gret == AVERROR_EOF) {
            a->eof = 1;
            break;
        }
        if (gret != AVERROR(EAGAIN)) {
            return AV_SHIM_ERR;
        }

        int dret = avcodec_receive_frame(a->dec, a->frame);
        if (dret == 0) {
            double tb = av_q2d(a->tb);
            int sr = a->dec->sample_rate;
            int64_t pts = a->frame->best_effort_timestamp;
            double f_start = (pts != AV_NOPTS_VALUE)
                ? (double)pts * tb - a->file_start
                : (a->next_sample_pts != INT64_MIN ? (double)a->next_sample_pts / (double)sr : a->trim_start);
            double f_end = f_start + (double)a->frame->nb_samples / (double)sr;
            a->next_sample_pts = (int64_t)llround(f_end * (double)sr);

            if (f_end > a->trim_start - 0.05) {
                a->frame->pts = (int64_t)llround((f_start - a->trim_start) * (double)sr);
                if (a->frame->ch_layout.order == AV_CHANNEL_ORDER_UNSPEC && a->frame->ch_layout.nb_channels > 0) {
                    av_channel_layout_default(&a->frame->ch_layout, a->frame->ch_layout.nb_channels);
                }
                av_buffersrc_add_frame_flags(a->src, a->frame, AV_BUFFERSRC_FLAG_KEEP_REF);
            }
            av_frame_unref(a->frame);
            continue;
        }
        if (dret == AVERROR_EOF || (dret == AVERROR(EAGAIN) && a->draining_dec)) {
            if (!a->draining_graph) {
                a->draining_graph = 1;
                av_buffersrc_add_frame_flags(a->src, NULL, 0);
            } else {
                a->eof = 1;
                break;
            }
            continue;
        }
        if (dret != AVERROR(EAGAIN)) {
            return AV_SHIM_ERR;
        }

        int rret = av_read_frame(a->fmt, a->pkt);
        if (rret < 0) {
            a->draining_dec = 1;
            avcodec_send_packet(a->dec, NULL);
            continue;
        }
        if (a->pkt->stream_index == a->stream_idx) {
            avcodec_send_packet(a->dec, a->pkt);
        }
        av_packet_unref(a->pkt);
    }
    return written;
}
