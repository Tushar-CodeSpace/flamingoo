# SSH and Ansible Automation Tasks

`flamingoo` includes built-in `uses:` modules for SSH remote execution, file transfer, and pre-loaded Ansible modules/playbooks. Credentials are always loaded from encrypted `flamingoo` secrets (never written into YAML or passed on the command line).

## Worker Prerequisites

Install these optional packages on the worker host depending on which modules you use:

```bash
# Required for ansible/ssh-exec@v1 and ansible/ssh-copy@v1
sudo apt-get install -y openssh-client

# Required only when using password_secret (instead of key_secret)
sudo apt-get install -y sshpass

# Required for ansible/ping, apt, systemd, module, and playbook
sudo apt-get install -y ansible-core python3
```

## Storing Credentials as Secrets

Never place passwords or SSH private keys directly in pipeline YAML. Store them via the UI (**Secrets**) or CLI, then allowlist them under `jobs.<id>.secrets`:

```bash
# Password authentication
printf '%s\n' 'your-ssh-password' | flamingoo-cli secret set SSH_PASSWORD --scope global

# SSH private key authentication (or paste via the Secrets UI)
flamingoo-cli secret set SSH_PRIVATE_KEY --scope global < ~/.ssh/id_ed25519
```

All secret values are encrypted at rest with `XChaCha20-Poly1305` and redacted from logs before persistence or SSE streaming.

## Pre-Loaded Modules

| Module | Purpose |
| --- | --- |
| `ansible/ssh-exec@v1` | Execute commands or multi-line scripts over SSH (`key_secret` or `password_secret`). |
| `ansible/ssh-copy@v1` | Copy files or directories to remote hosts over SCP. |
| `ansible/ping@v1` | Verify SSH and Python connectivity using `ansible.builtin.ping`. |
| `ansible/apt@v1` | Install, upgrade, or remove Debian/Ubuntu packages via `ansible.builtin.apt`. |
| `ansible/systemd@v1` | Start, stop, restart, reload, or enable services via `ansible.builtin.systemd`. |
| `ansible/module@v1` | Run any pre-loaded Ansible module (`copy`, `file`, `lineinfile`, `user`, `shell`, `stat`, etc.). |
| `ansible/playbook@v1` | Run an inline YAML playbook (`with.playbook`) or repository file (`with.playbook_file`). |

## Common Inputs

| Input | Default | Description |
| --- | --- | --- |
| `host` | required | Single host/IP or comma-separated list (e.g. `10.0.0.10,10.0.0.11`). |
| `user` | required | SSH username. |
| `port` | `22` | SSH port. |
| `key_secret` | none | Secret name holding the SSH private key (written to a temporary `0600` file and deleted on exit). |
| `password_secret` | none | Secret name holding the SSH password (passed via `SSHPASS` with `sshpass -e` or `0600` extra-vars file). |
| `become` | `false` | Escalate privileges with `sudo`. |
| `become_password_secret` | none | Optional secret name holding the `sudo` password (Ansible modules/playbooks). |
| `strict_host_key_checking` | `accept-new` | OpenSSH host key policy (`accept-new`, `yes`, or `no`). |
| `connect_timeout` | `15` | Connection timeout in seconds. |

## Example Pipeline (SSH + Pre-Loaded Ansible Modules)

```yaml
schema_version: 1
name: deploy-web-server
on:
  manual:
    enabled: true
jobs:
  provision:
    runs_on: [self-hosted, linux, shell]
    secrets:
      - SSH_PRIVATE_KEY
      - SSH_PASSWORD
    steps:
      - id: ping
        name: Verify connectivity
        uses: ansible/ping@v1
        with:
          host: 10.0.0.10,10.0.0.11
          user: deploy
          key_secret: SSH_PRIVATE_KEY

      - id: install_nginx
        name: Install nginx
        uses: ansible/apt@v1
        with:
          host: 10.0.0.10,10.0.0.11
          user: deploy
          key_secret: SSH_PRIVATE_KEY
          become: "true"
          name: nginx
          state: present
          update_cache: "true"

      - id: ensure_dir
        name: Ensure app directory exists
        uses: ansible/module@v1
        with:
          host: 10.0.0.10,10.0.0.11
          user: deploy
          password_secret: SSH_PASSWORD
          become: "true"
          module: ansible.builtin.file
          args: path=/opt/app state=directory mode=0755

      - id: copy_config
        name: Upload config
        uses: ansible/ssh-copy@v1
        with:
          host: 10.0.0.10,10.0.0.11
          user: deploy
          key_secret: SSH_PRIVATE_KEY
          src: ./nginx.conf
          dest: /tmp/nginx.conf

      - id: restart_nginx
        name: Restart and enable nginx
        uses: ansible/systemd@v1
        with:
          host: 10.0.0.10,10.0.0.11
          user: deploy
          key_secret: SSH_PRIVATE_KEY
          become: "true"
          name: nginx
          state: restarted
          enabled: "true"

      - id: smoke
        name: Verify over SSH
        uses: ansible/ssh-exec@v1
        with:
          host: 10.0.0.10,10.0.0.11
          user: deploy
          key_secret: SSH_PRIVATE_KEY
          command: |
            systemctl is-active nginx
            uptime
```

## Running a Playbook

```yaml
      - id: playbook
        name: Apply server playbook
        uses: ansible/playbook@v1
        with:
          host: 10.0.0.10
          user: deploy
          key_secret: SSH_PRIVATE_KEY
          become: "true"
          check: "false"
          diff: "true"
          playbook: |
            - hosts: targets
              tasks:
                - name: Ensure curl and jq are installed
                  ansible.builtin.apt:
                    name:
                      - curl
                      - jq
                    state: present
```

You can also pass `playbook_file: ./playbooks/site.yml` instead of inline `playbook`.

## Security Notes

- Temporary private keys, Ansible inventories, and `extra-secrets.json` files are created inside a mode-`0700` temp directory with mode `0600` and removed via `trap ... EXIT`.
- Passwords are never placed on the process command line (`sshpass -e` reads `SSHPASS` from the environment; Ansible reads `extra-secrets.json`).
- Secret variable names are strictly validated (`^[A-Za-z_][A-Za-z0-9_]*$`) before lookup; arbitrary shell interpolation is never used.
