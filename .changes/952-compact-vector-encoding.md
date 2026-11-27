### Changed

- Vectors are stored compactly on disk: the WAL and the Parquet checkpoint
  write a vector's packed coordinates as one base64 payload instead of a
  tagged JSON object per coordinate. A 10k × 384 FLOAT32 store shrinks from
  67 MB to 21 MB and opens about 3× faster. New WAL segments use the
  `MDBWAL03`/`MDBWAL04` magics and checkpoints write manifest version 7/8;
  older stores open, migrate on open and keep every value, while older
  binaries refuse a store this version has written to before changing it.
