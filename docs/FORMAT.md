# Super Mega Baseball: Extra Innings — file format notes

Everything here was worked out from the shipped game files (Steam, D3D11 build).
Offsets are little-endian. "LEB128" means an unsigned base-128 varint.

## Engine

The game runs on **Sony PhyreEngine** with Metalhead's own layer on top
(`D3D11/metaltech` = engine content, `D3D11/bigfly` = game content; "Big Fly" was
the project's codename). Third-party pieces: **FMOD Ex** (audio, `fmodex.dll`),
**CEGUI** (UI: layouts, imagesets, fonts, schemes) and **SQLite** (game database).

Almost every asset is a PhyreEngine *binary cluster* renamed to `*.mt`, e.g.
`TeamLogos.imageset.mt` or `Stadium01.DAE.mt`. The part before `.mt` is the
original source file the cluster was built from.

| Folder / pattern | Content |
|---|---|
| `bigfly/media/database/bigfly.sqlite.mt` | default SQLite database in a `RawDataBlock` |
| `bigfly/media/database/bigfly.sqlite` | plain SQLite working copy written by the game |
| `bigfly/media/gui/imagesets/*.imageset.mt` | CEGUI imageset XML + its texture |
| `bigfly/media/gui/layouts/*.layout.mt` | CEGUI window layout XML |
| `bigfly/media/gui/fonts/*.font.mt`, `schemes/*.scheme.mt` | CEGUI font / scheme / LookNFeel XML |
| `bigfly/media/gui/animations/*.anims.mt` | CEGUI animation XML |
| `bigfly/media/maps/**/*.{dds,png,tga,jpg}.mt` | textures |
| `**/*.DAE.mt` | models/scenes exported from Collada |
| `**/*.ags.mt` | animation sets |
| `**/*.plv.mt`, `*.plvp.mt` | levels |
| `**/*.fx#<hash>.mt` | compiled shader variants |
| `bigfly/media/audio/*.fsb` | FMOD FSB5 sound banks (Vorbis) |

## Cluster layout

```
offset  size
0x00    0x54   PClusterHeader (21 x u32, the first is the magic)
0x54    nsSize packed namespace (schema)
...     36*n   instance list headers
...     total  instance data (per list: objects, then arrays)
...            user fixup data (NUL separated strings)
...     12*n   user fixup table: (type id, size, offset into the data above)
...            header class instances (4 bytes each) and children (16 bytes each), unused here
...            pointer-array fixups, pointer fixups, array fixups (in that order)
...            GPU data: texture mips, vertex and index buffers
```

### Header (`PClusterHeaderBase` + `PClusterHeaderD3D11`)

| off | field | notes |
|---|---|---|
| 0x00 | `m_phyreMarker` | `"RYHP"` ('PHYR' little endian) |
| 0x04 | `m_size` | header size, 0x54 |
| 0x08 | `m_packedNamespaceSize` | |
| 0x0C | `m_platformID` | `"11XD"` = D3D11 |
| 0x10 | `m_instanceListCount` | |
| 0x14 | `m_arrayFixupSize` / 0x18 `m_arrayFixupCount` | |
| 0x1C | `m_pointerFixupSize` / 0x20 `m_pointerFixupCount` | |
| 0x24 | `m_pointerArrayFixupSize` / 0x28 `m_pointerArrayFixupCount` | |
| 0x2C | `m_pointersInArraysCount` | |
| 0x30 | `m_userFixupCount` / 0x34 `m_userFixupDataSize` | |
| 0x38 | `m_totalDataSize` | sum of instance list sizes |
| 0x3C | `m_headerClassInstanceCount` / 0x40 `m_headerClassChildCount` | 0 in this game |
| 0x44 | `m_physicsEngineID` | |
| 0x48 | `m_indexBufferSize` / 0x4C `m_vertexBufferSize` | |
| 0x50 | `m_maxTextureBufferSize` | size of the largest mip level |

The header class is itself described by the schema, which is how these names are known.

### Packed namespace (schema)

```
u32 marker 0x01020304, u32 size, u32 typeCount, u32 classCount,
u32 dataMemberCount, u32 stringTableSize, u32 defaultBufferCount, u32 defaultBufferSize
u32  typeNameOffset[typeCount]                          primitive types (PUInt32, PChar, ...)
ClassDescriptor[classCount]   9 x u32: superClassId, packedSize, nameOffset, memberCount,
                               offsetFromParent, offsetToBase, offsetToBaseInAllocatedBlock,
                               flags, defaultBufferOffset
DataMember[dataMemberCount]   6 x u32: nameOffset, typeId, valueOffset, sizeInBytes, flags, fixedArraySize
char strings[stringTableSize]
u8   defaultBuffers[defaultBufferSize]                   only in some level files
```

* Class ids are 1-based (instance lists and `superClassId` use them).
* Member `typeId < typeCount` indexes the primitive type list; otherwise it is
  class `typeId - typeCount` (1-based).
* Members are listed per class in class order; offsets are absolute within the
  object (base classes start at 0).
* `packedSize`: low 16 bits = object size, top nibble = layout kind. Kind 2 is a
  plain memory image (headers, matrices); kind 3 is the *packed* serialisation, where
  every pointer or array is a 1-byte placeholder resolved by fixups.

### Instance lists

Header: 9 × u32 `classId, count, size, objectsSize, arraysSize,
pointersInArraysCount, arrayFixupCount, pointerFixupCount, pointerArrayFixupCount`.

Data: `count` objects of the class size (`objectsSize` may include 1 byte of
padding), followed by `arraysSize` bytes of array storage. Arrays are placed in
order at 2-byte alignment. Every list except the last is padded so its total size
is a multiple of 8.

### Array fixups (partly decoded)

For textures, GUI assets, fonts, the database and UI animations (578 of 900 files), the
array fixup stream is a sequence of groups per instance list:

```
u8      header        0x00 = sizes present, 0x08 = NUL-terminated strings (no size)
LEB128  memberCode    (byte offset of the placeholder inside the object << 1) | 1
repeat for each object in the list:
    [LEB128 size]     only when header == 0x00
    LEB128  offset    absolute offset inside the list's arrays region
```

`PArray<T>` stores `u32 m_count` 4 bytes before its `m_els` placeholder; for
byte arrays it equals the array size. With these rules, the editor re-lays-out an
arrays region after a blob grows or shrinks. It only allows that when re-encoding
the untouched file reproduces it byte for byte.

The editor only *re-encodes* this simple form (headers 0x00/0x08, every object present).
Decoding uses the general grammar below.

### Fixup stream grammar (pointer, pointer-array and array fixups)

All three streams (decoded in `core/src/phyre/fixups.rs`) share one grammar. For each
instance list in turn, groups follow until that list's count for the stream is reached:

```
u8      header        low 3 bits = presence mode, other bits are stream specific
LEB128  member        even: global data-member index << 1 (the schema's members flattened in
                      class order); odd: (byte offset of the placeholder << 1) | 1
[...]                 pointer fixups with SHARED_LIST: LEB target list
presence              which objects carry the member:
                        0  all objects
                        1  runs that share one entry: u8 kind, entry, objects (kind 2/5 =
                           count + indices, 3 = all but listed, 4 = bitmask, 6 = start,
                           stride, count), repeated until every object is covered
                        2  count, object indices; then one entry each
                        3  count, indices of objects *without* it; entries for the rest
                        4  bitmask (ceil(n/8) bytes, LSB first); entries for set bits
                        5  count, then (LEB object, entry) pairs; object omitted if n == 1
                        6  start, stride, count; one entry each
entries               stream specific, see below
```

Object indices inside presence lists are one byte when the list has at most 256
objects, LEB128 otherwise. Mode 5 always uses LEB128.

**Array fixups.** Header bit 0x08 marks NUL-terminated strings, where the entry is
`LEB offset` into the list's arrays region. Otherwise it is `LEB element count, LEB offset`.

**Pointer-array fixups** (arrays of pointers, `PArray<T*>`, `PSharray<T*>` with count > 1).
The entry is `LEB pointer count, LEB offset`.

**Pointer fixups.** Each resolved pointer counts as one fixup.

| header bit | meaning |
|---|---|
| 0x08 SINGLE | one pointer, no element count |
| 0x10 TARGETS_LIST | target is an instance-list object, otherwise a user fixup (1-based) |
| 0x20 SHARED_LIST | the target list follows the member, once for the group |
| 0x40 OBJECT_START | points at the start of the object, otherwise a byte offset follows |

Entry: `LEB index`, `[LEB list]` unless shared, `[LEB offset]` unless OBJECT_START,
`[LEB count]` unless SINGLE (a run of objects, e.g. `PArray<PMatrix4>`). For a member
listed in the pointer-array stream, an element index follows instead of the count.

All shipped files decode with every byte accounted for, except shaders (`*.fx`), some GUI
animation sets and animation-only scenes (`*_Anims.DAE.mt`), which use a few more modes
(presence 7, user pointers without OBJECT_START).

### User fixups

Named references resolved at load time, e.g. `PTexture2D` (type `PClassDescriptor`)
and texture formats `DXT1`/`DXT3`/`DXT5`/`RGBA8`/`ARGB8` (type `PTextureFormatBase`).

## Models (`*.DAE.mt`)

Decoded by `core/src/assets/model.rs`. Exports are Z-up (3ds Max → Collada).

* `PMeshInstance` → `m_mesh` (`PMesh`) and `m_localToWorldMatrix` (`PWorldMatrix`).
  Placement comes from the `PNode` tree: `m_localMatrix` is a column-major 4×4 at 0x04,
  `m_parent` is at 0x01, and `m_name` is a string at 0x44. The node whose `m_worldMatrix` points
  at the same `PWorldMatrix` owns the instance. The stored world matrices are runtime garbage.
* `PMesh` → `m_meshSegments` (0x04, run of `PMeshSegment`) and `m_defaultMaterials` at 0x1E
  (`PSharray<PMaterial*>`: u32 count, then a single pointer at 0x22 when count = 1, a pointer
  array otherwise). Skinned meshes also carry skeleton matrices, bounds, names and parents.
* `PMeshSegment` has u32 `materialIndex` at 0x00, `primitiveType` at 0x0D (always 2 = triangle
  list), and `m_vertexData` at 0x15 (run of `PDataBlock`). Its inline index block starts at 0x16:
  +0x08 element count, +0x0C type (12 = u16), +0x13 byte offset in the index buffer,
  +0x17 byte size.
* `PDataBlock` has stride at 0x00, element count at 0x04, `m_streams` at 0x0C (one `PVertexStream`),
  byte offset in the vertex buffer at 0x13 and size at 0x17. Each block holds **one** stream,
  non-interleaved.
* `PVertexStream` has its offset at 0x00, `m_renderDataType` at 0x04 (user fixup with the
  semantic: `Vertex`, `Normal`, `ST`, `Color`, `Tangent`, `Binormal`, `SkinnableVertex`,
  `SkinnableNormal`, `SkinWeights`, `SkinIndices`), type at 0x05 (2 = float, 3 = float4 weights,
  0x13 = u8×4 indices) and set at 0x06. Positions, normals, colours and UVs are all float3.
  `ST` set 1 is the texture UV (V up), and set 2 is usually the lightmap UV.
* GPU data is the index buffer (`m_indexBufferSize`) followed by the vertex buffer.
* `PMaterial` → `m_effectVariant` (an import) and `m_parameterBuffer`. A `PParameterBuffer`
  object is a 32-byte header plus the effect's parameter block. The layout comes from the
  `PShaderParameterDefinition`s it points at (0x14), each with its name as a string at 0x04 and
  `m_bufferLoc.m_offset` relative to the object. Values such as `MaterialColour` (float4) sit
  inline. A texture parameter (type 66, e.g. `TextureSampler`, `LightMapSampler`) holds its
  texture at offset + 16 as a type-17 user fixup, whose value is a **big-endian u16, 0-based
  index into the `PAssetReferenceImport` list**. That import's `m_id` is the texture path.
* `PAssetReference.m_id` (`file.DAE#Name`) names materials, meshes and nodes.

## Textures (`PTexture2D`, 22 packed bytes)

| off | type | field |
|---|---|---|
| 0x00 | u8 | `m_format` placeholder (→ user fixup with the format name) |
| 0x01 | u8 | `m_memoryType` (always 3) |
| 0x02 | u32 | `m_mipmapCount`: mips below the top level |
| 0x06 | u32 | `m_maxMipLevel`: `mipmapCount` if > 0, else `floor(log2(max(w,h)))` |
| 0x0A | u32 | `m_textureFlags` (0 or 2) |
| 0x0E | u32 | `m_width` |
| 0x12 | u32 | `m_height` |

The GPU data is the whole mip chain, level 0 first, sized exactly like a DDS chain.
Rows are stored **bottom-up**, so every texture must be flipped vertically to look right.
For DXT this can be done losslessly per 4×4 block: reverse the 4 index rows,
including the 12-bit rows of DXT5 alpha indices.
`RGBA8` is stored as bytes R,G,B,A and `ARGB8` as B,G,R,A.

## CEGUI assets

`Layout`, `Imageset`, `Font` and `Scheme` derive from
`RawDataBlock { PArray<PUInt8> mData }` and add a name string (and `PSharray`s of
dependencies). `mData` holds the original XML, sometimes with a UTF-8 BOM. An
imageset also contains one `PTexture2D`. Its `<Image XPos= YPos= Width= Height=>`
coordinates are in upright texture pixels.

## Database

`bigfly.sqlite.mt` is a cluster with one `RawDataBlock` whose `mData` is a complete
SQLite 3 database (teams, players, appearance, modifiers, options, ...). The loose
`bigfly.sqlite` next to it is a plain SQLite file the game writes while running.

## Audio

`*.fsb` files are FMOD FSB5 banks (version 1, mode 15 = Vorbis), e.g. `UmpireCalls.fsb`:
578 stereo samples at 48 kHz. Decoding, replacing and writing live in `core/src/assets/fsb.rs`;
`core/examples/fsbtool.rs` checks every bank (`check`), dumps seek tables (`seek`) and exports WAVs.

```
0x00  "FSB5", version, sample count, sample-header size, names size, data size, mode
0x1C  flags (1), 4 zero bytes, 16-byte hash, 8 bytes        (header is 0x3C for version 1)
...   sample headers: u64 packed + optional chunks
...   names: u32 offset per sample (from the section start), NUL-terminated strings,
      zero-padded so the data section starts on a 32-byte boundary
...   data: one region per sample, each padded to 32 bytes
...   one trailing 0x00 byte (kept as is)
```

Packed sample header (u64): bit 0 = chunks follow, bits 1-4 frequency code
(8 = 44100, 9 = 48000, ...), bits 5-6 channel code (0 = mono, 1 = stereo), bits 7-33
data offset / 32, bits 34-63 sample count. Each chunk header is a u32: bit 0 = another
chunk follows, bits 1-24 size, bits 25-31 type (1 channels, 2 frequency, 3 loop, 11 Vorbis).

Vorbis data in a sample's region is a list of raw Vorbis audio packets, each prefixed with a
u16 length, with no Ogg pages and no header packets. The type-11 chunk is
`u32 setup key, u32 seek-table bytes, (u32 granule, u32 byte offset)*`. There is one seek
entry per whole second inside the sound: the last packet whose granule (end position) is
at or before that second, with the packet's offset in the region.

The setup header is not stored. FMOD finds it in a table built into its runtime by the key.
The identification and setup headers can be regenerated with libvorbis (stock 1.2.3–1.3.7 and
the aoTuV build give identical output) for the encoder settings FMOD used:

| key | used by | libvorbis settings |
|---|---|---|
| `A4F5A3FC` | every bank except stadiumMusic | stereo, quality 0.7 (32–48 kHz give the same header) |
| `BE82E3B1` | stadiumMusic.fsb | stereo, quality 0.6 (this key is the CRC-32 of the header) |

For `A4F5A3FC`, the key is not the CRC-32 of the header (that is `A4F666FC`). Other keys are
looked up by trying the CRC-32 of libvorbis headers at quality -0.1 to 1.0. To replace a
sound, the new audio is resampled to the original's rate and channel count and encoded at
the same quality. It reuses the original key, so the game decodes it with a header it
already has. An unmodified bank is written back byte for byte.

The FMOD event data in `bigfly.fdp.mt` refers to each sound by bank and index and also
stores its length in milliseconds (e.g. `amb_MotorYard_citybkgrd_02`: 49833 ms). The editor
does not update that length when a sound is replaced.
