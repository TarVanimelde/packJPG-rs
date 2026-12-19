#include "codec_pipeline.h"
#include "bitops.h"

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <memory>
#include <new>

namespace {

int run_oracle_ctx(
    const std::uint8_t* in_ptr,
    std::size_t in_len,
    bool discard_meta,
    int err_tol,
    bool auto_set,
    const std::uint8_t* nois_trs_4,
    const std::uint8_t* segm_cnt_4,
    std::uint8_t** out_ptr,
    std::size_t* out_len,
    int* out_errlevel,
    char* err_buf,
    std::size_t err_buf_len) {
    if (out_ptr) *out_ptr = nullptr;
    if (out_len) *out_len = 0;
    if (out_errlevel) *out_errlevel = 2;
    if (err_buf && err_buf_len > 0) err_buf[0] = '\0';

    auto set_err = [&](const char* msg, int level) {
        if (out_errlevel) *out_errlevel = level;
        if (err_buf && err_buf_len > 0) {
            const std::size_t n = std::min(err_buf_len - 1, std::strlen(msg));
            std::memcpy(err_buf, msg, n);
            err_buf[n] = '\0';
        }
    };

    try {
        if (in_ptr == nullptr || in_len < 2) {
            set_err("input buffer too small", 2);
            return 0;
        }

        CodecContext ctx;
        ctx.disc_meta = discard_meta;
        ctx.err_tol = std::clamp(err_tol, 1, 2);
        ctx.auto_set = auto_set;
        ctx.action = A_COMPRESS;
        if (!auto_set) {
            for (int i = 0; i < 4; ++i) {
                ctx.nois_trs[i] = nois_trs_4[i];
                ctx.segm_cnt[i] = segm_cnt_4[i];
            }
        }

        ctx.str_in = std::make_unique<MemoryReader>(in_ptr, in_len);
        auto mem_out = std::make_unique<MemoryWriter>();
        MemoryWriter* mem_out_ptr = mem_out.get();
        ctx.str_out = std::move(mem_out);

        unsigned char magic[2] = {0, 0};
        ctx.str_in->read(magic, 2);
        if (magic[0] == 0xFF && magic[1] == 0xD8) {
            ctx.filetype = F_JPG;
            ctx.jpgfilename = "JPG in memory";
            ctx.pjgfilename = "PJG in memory";
        } else if (magic[0] == kPjgMagic[0] && magic[1] == kPjgMagic[1]) {
            ctx.filetype = F_PJG;
            ctx.pjgfilename = "PJG in memory";
            ctx.jpgfilename = "JPG in memory";
        } else {
            set_err("filetype of input stream is unknown", 2);
            return 0;
        }

        ctx.reset_buffers();
        process_standard_file(ctx);

        if (out_errlevel) *out_errlevel = ctx.errorlevel;
        if (ctx.errorlevel > 0 && err_buf && err_buf_len > 0) {
            const std::size_t n = std::min(err_buf_len - 1, ctx.errormessage.size());
            std::memcpy(err_buf, ctx.errormessage.data(), n);
            err_buf[n] = '\0';
        }

        if (ctx.errorlevel >= ctx.err_tol) {
            return 0;
        }

        if (out_ptr) {
            std::vector<std::uint8_t> data = mem_out_ptr->take_data();
            const std::size_t sz = data.size();
            std::uint8_t* raw = static_cast<std::uint8_t*>(std::malloc(sz > 0 ? sz : 1));
            if (!raw) {
                set_err(kMemErrMsg, 2);
                return 0;
            }
            if (sz > 0) {
                std::memcpy(raw, data.data(), sz);
            }
            *out_ptr = raw;
            if (out_len) *out_len = sz;
        }
        return 1;
    } catch (const std::bad_alloc&) {
        set_err(kMemErrMsg, 2);
        return 0;
    } catch (const std::exception& e) {
        set_err(e.what(), 2);
        return 0;
    } catch (...) {
        set_err("unexpected internal exception", 2);
        return 0;
    }
}

} // namespace

extern "C" {

int oracle_convert(
    const std::uint8_t* in_ptr,
    std::size_t in_len,
    int discard_meta,
    int err_tol,
    std::uint8_t** out_ptr,
    std::size_t* out_len,
    int* out_errlevel,
    char* err_buf,
    std::size_t err_buf_len) {
    return run_oracle_ctx(
        in_ptr,
        in_len,
        discard_meta != 0,
        err_tol,
        true,
        nullptr,
        nullptr,
        out_ptr,
        out_len,
        out_errlevel,
        err_buf,
        err_buf_len);
}

int oracle_compress_custom(
    const std::uint8_t* in_ptr,
    std::size_t in_len,
    const std::uint8_t* nois_trs_4,
    const std::uint8_t* segm_cnt_4,
    int discard_meta,
    int err_tol,
    std::uint8_t** out_ptr,
    std::size_t* out_len,
    int* out_errlevel,
    char* err_buf,
    std::size_t err_buf_len) {
    if (out_ptr) {
        *out_ptr = nullptr;
    }
    if (out_len) {
        *out_len = 0;
    }
    if (out_errlevel) {
        *out_errlevel = 2;
    }
    if (err_buf && err_buf_len > 0) {
        err_buf[0] = '\0';
    }
    if (!nois_trs_4 || !segm_cnt_4) {
        if (err_buf && err_buf_len > 0) {
            std::snprintf(err_buf, err_buf_len, "null compression settings pointer");
        }
        return 0;
    }
    for (int i = 0; i < 4; ++i) {
        if (nois_trs_4[i] > 10 || segm_cnt_4[i] < 1 || segm_cnt_4[i] > 49) {
            if (err_buf && err_buf_len > 0) {
                std::snprintf(err_buf, err_buf_len, "invalid compression settings");
            }
            return 0;
        }
    }
    if (!in_ptr || in_len < 2 || in_ptr[0] != 0xFF || in_ptr[1] != 0xD8) {
        if (err_buf && err_buf_len > 0) {
            std::snprintf(err_buf, err_buf_len, "compress_custom expects a JPEG input stream");
        }
        return 0;
    }

    return run_oracle_ctx(
        in_ptr,
        in_len,
        discard_meta != 0,
        err_tol,
        false,
        nois_trs_4,
        segm_cnt_4,
        out_ptr,
        out_len,
        out_errlevel,
        err_buf,
        err_buf_len);
}

void oracle_free(std::uint8_t* ptr) {
    std::free(ptr);
}

} // extern "C"
