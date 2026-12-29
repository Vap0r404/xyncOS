# Microsoft Secure Boot certificates

Public certificates from
<https://github.com/microsoft/secureboot_objects> (`PreSignedObjects`), identical
to the ones in sbctl 0.18. `build-iso.sh` adds them to the key files on the ISO, so
that enrolling those does not stop Windows, or firmware on graphics cards and other
devices, from starting. `db` holds what may boot; `KEK` lets Windows Update
revoke vulnerable boot loaders.
