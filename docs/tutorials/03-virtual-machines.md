# 3. Put a virtual machine in Git

You need a cluster with KubeVirt and an existing `VirtualMachine`, here `db` in
namespace `shop`.

## Check its health

```sh
dhruva vm-health --namespace shop db
```

It says whether the VM is healthy, stopped on purpose or broken, and quotes the
conditions behind that. The rules follow the KubeVirt source and are not yet
well tried on real clusters.

## Write it out

```sh
mkdir -p vms
dhruva import-vm db -n shop > vms/db.yaml
```

Only the cluster is read. The export is refused if a controller owns the VM or if
something looks like a credential. Inline cloud-init needs
`--allow-inline-user-data`. **Read the file before you commit it.** It keeps the
MAC address and firmware identity, so do not use it for a second VM.

## Preview

Commit and push the file, then:

```sh
dhruva plan --app db --repo https://github.com/you/repo --path vms \
  --namespace shop --allow-kind kubevirt.io/VirtualMachine
```

An export of an unchanged VM plans as `unchanged`.

## Data is protected

Deleting a VM also deletes disks made from its templates. VMs, volumes and
claims are therefore kept unless the object is annotated
`dhruva.zyvor.dev/prune: allow`, and then each must be named with
`--accept-data-loss`.

Before an apply, `data-loss` lists the disks, claims and snapshots the change
would destroy or leave unused. It takes the same options as `plan`, changes
nothing, and `apply` does not depend on it:

```sh
dhruva data-loss --app db --repo https://github.com/you/repo --path vms \
  --namespace shop --allow-kind kubevirt.io/VirtualMachine
```

`lint` reads a commit without a cluster and reports passwords and keys in
cloud-init data, missing sizes and contradicting run settings, without showing
what it found:

```sh
dhruva lint --repo https://github.com/you/repo --path vms
```

Before draining a node, `vm-migratable` says whether each VM can live migrate
and why not, or that it is uncertain:

```sh
dhruva vm-migratable db -n shop
```

Next: [review in CI](04-review-in-ci.md).
