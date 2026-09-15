# NTFS test images

`testfs1` is a 2 MiB NTFS volume copied from the
[`ntfs` crate](https://github.com/ColinFinck/ntfs) by Colin Finck
(`testdata/testfs1`, MIT OR Apache-2.0). It was made on Linux with `mkntfs`
and filled through `ntfs-3g`, so it checks the parser against another
implementation's output. The upstream script that created it:

```sh
dd if=/dev/zero of=testfs1 bs=1k count=2048
mkntfs -c 512 -L mylabel -F testfs1
mount -t ntfs-3g -o loop testfs1 mnt && cd mnt
touch -m -t 202101011337 empty-file
echo -n 12345 > file-with-12345                               # resident data
for i in {1..200}; do echo -n 12345 >> 1000-bytes-file; done  # non-resident
echo -n 12345 > sparse-file                                   # sparse, data at both ends
tr '\0' '1' < /dev/zero | dd of=sparse-file seek=500000 bs=1 count=5
mkdir many_subdirs && cd many_subdirs && for i in {1..512}; do mkdir $i; done
```

7-Zip (`7z l testfs1`) independently lists 17 files, 515 folders and
1,504,530 bytes, which `tests/image.rs` checks.
