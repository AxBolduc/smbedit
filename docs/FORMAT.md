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

Models, levels and skeletal animation use richer encodings (headers other than
0x00/0x08, delta-coded object indices). Decoding those is the main open task.

### Pointer and pointer-array fixups (not decoded)

These look like `[header][memberCode][targets…]`, where targets are small indices
(objects or user fixups) rather than byte offsets. Their offsets into the arrays
region appear to be relative. That is why resizing arrays leaves them unchanged.

### User fixups

Named references resolved at load time, e.g. `PTexture2D` (type `PClassDescriptor`)
and texture formats `DXT1`/`DXT3`/`DXT5`/`RGBA8`/`ARGB8` (type `PTextureFormatBase`).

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

`*.fsb` files are FMOD FSB5 banks with Vorbis audio (e.g. `UmpireCalls.fsb`:
578 samples, 48 kHz). Sample headers pack frequency, channels, the data offset (×32)
and the sample count in a u64.
