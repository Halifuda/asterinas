// SPDX-License-Identifier: MPL-2.0

#ifndef SQFS_SHA256_H
#define SQFS_SHA256_H

/*
 * SHA-256 for the squashfs image and content checks. The implementation
 * follows FIPS 180-4 and was written for these tests rather than taken from
 * an upstream project. Every helper is static inline so the header can be
 * shared by both test binaries without a third translation unit.
 */

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define SQFS_SHA256_HEX_LEN 65

struct sha256_ctx {
	uint32_t state[8];
	uint64_t bits;
	unsigned char buf[64];
	size_t used;
};

static const uint32_t SHA256_K[64] = {
	0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
	0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
	0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
	0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
	0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
	0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
	0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
	0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
	0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
	0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
	0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};

static inline uint32_t sha256_ror(uint32_t value, unsigned int shift)
{
	return (value >> shift) | (value << (32 - shift));
}

static inline void sha256_block(struct sha256_ctx *ctx,
				const unsigned char *block)
{
	uint32_t words[64];
	uint32_t a, b, c, d, e, f, g, h;
	int i;

	for (i = 0; i < 16; i++)
		words[i] = ((uint32_t)block[i * 4] << 24) |
			   ((uint32_t)block[i * 4 + 1] << 16) |
			   ((uint32_t)block[i * 4 + 2] << 8) |
			   (uint32_t)block[i * 4 + 3];
	for (i = 16; i < 64; i++) {
		uint32_t s0 = sha256_ror(words[i - 15], 7) ^
			      sha256_ror(words[i - 15], 18) ^
			      (words[i - 15] >> 3);
		uint32_t s1 = sha256_ror(words[i - 2], 17) ^
			      sha256_ror(words[i - 2], 19) ^
			      (words[i - 2] >> 10);

		words[i] = words[i - 16] + s0 + words[i - 7] + s1;
	}

	a = ctx->state[0];
	b = ctx->state[1];
	c = ctx->state[2];
	d = ctx->state[3];
	e = ctx->state[4];
	f = ctx->state[5];
	g = ctx->state[6];
	h = ctx->state[7];
	for (i = 0; i < 64; i++) {
		uint32_t s1 = sha256_ror(e, 6) ^ sha256_ror(e, 11) ^
			      sha256_ror(e, 25);
		uint32_t ch = (e & f) ^ (~e & g);
		uint32_t t1 = h + s1 + ch + SHA256_K[i] + words[i];
		uint32_t s0 = sha256_ror(a, 2) ^ sha256_ror(a, 13) ^
			      sha256_ror(a, 22);
		uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
		uint32_t t2 = s0 + maj;

		h = g;
		g = f;
		f = e;
		e = d + t1;
		d = c;
		c = b;
		b = a;
		a = t1 + t2;
	}
	ctx->state[0] += a;
	ctx->state[1] += b;
	ctx->state[2] += c;
	ctx->state[3] += d;
	ctx->state[4] += e;
	ctx->state[5] += f;
	ctx->state[6] += g;
	ctx->state[7] += h;
}

static inline void sha256_init(struct sha256_ctx *ctx)
{
	static const uint32_t init[8] = {
		0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
		0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
	};

	memcpy(ctx->state, init, sizeof(init));
	ctx->bits = 0;
	ctx->used = 0;
}

static inline void sha256_update(struct sha256_ctx *ctx, const void *data,
				 size_t len)
{
	const unsigned char *cursor = data;

	ctx->bits += (uint64_t)len * 8;
	while (len > 0) {
		size_t take = sizeof(ctx->buf) - ctx->used;

		if (take > len)
			take = len;
		memcpy(ctx->buf + ctx->used, cursor, take);
		ctx->used += take;
		cursor += take;
		len -= take;
		if (ctx->used == sizeof(ctx->buf)) {
			sha256_block(ctx, ctx->buf);
			ctx->used = 0;
		}
	}
}

static inline void sha256_final(struct sha256_ctx *ctx, unsigned char out[32])
{
	uint64_t bits = ctx->bits;
	unsigned char pad = 0x80;
	unsigned char zero = 0;
	unsigned char length[8];
	int i;

	sha256_update(ctx, &pad, 1);
	while (ctx->used != 56)
		sha256_update(ctx, &zero, 1);
	for (i = 0; i < 8; i++)
		length[i] = (unsigned char)(bits >> (56 - i * 8));
	sha256_update(ctx, length, 8);
	for (i = 0; i < 8; i++) {
		out[i * 4] = (unsigned char)(ctx->state[i] >> 24);
		out[i * 4 + 1] = (unsigned char)(ctx->state[i] >> 16);
		out[i * 4 + 2] = (unsigned char)(ctx->state[i] >> 8);
		out[i * 4 + 3] = (unsigned char)ctx->state[i];
	}
}

static inline void sqfs_sha256_hex(const void *data, size_t length,
				   char out[SQFS_SHA256_HEX_LEN])
{
	struct sha256_ctx ctx;
	unsigned char digest[32];
	int i;

	sha256_init(&ctx);
	sha256_update(&ctx, data, length);
	sha256_final(&ctx, digest);
	for (i = 0; i < 32; i++)
		snprintf(out + i * 2, 3, "%02x", digest[i]);
}

#endif
