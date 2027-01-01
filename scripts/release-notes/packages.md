These files are for `xps`, the package manager of xyncOS. There is nothing to download by hand:

```sh
doas xps sync
doas xps install NAME
```

**To install xyncOS, get the [live ISO](https://github.com/Vap0r404/xyncOS/releases/tag/iso-rolling).**

The packages are built and tested from `main`. `repo.toml` lists the current version of each, and `xps` only accepts it with the signature in `repo.toml.sig`. Of each package, the version before the current one stays here too.
