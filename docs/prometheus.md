# Metrics for Prometheus

An agent or a hub answers `GET /metrics` with its latest sample in
Prometheus's text format (decision 0091). A hub answers for every machine it
watches, so one target covers the fleet.

## Setting It Up

The commands are for an agent on Linux. For a hub, use `ztop pair --hub` and
port 7101. On a Mac the certificate is in
`~/Library/Application Support/ztop`.

1. On the machine that runs `ztop agent --tls`, get a token that can only
   read. The pairing code works once:

   ```sh
   code=$(ztop pair --json | jq -r .code)
   curl -s --cacert ~/.config/ztop/agent-cert.pem \
     https://localhost:7100/v1/pair -H 'Content-Type: application/json' \
     -d "{\"code\":\"$code\",\"read_only\":true}" | jq -r .token
   ```

2. Copy the token and `agent-cert.pem` to the Prometheus server. The token is
   a password, so keep it readable by Prometheus alone. The certificate is
   public. Never copy `agent-key.pem`.

3. Add the target. `server_name` stays `localhost` whatever the address,
   because that is the name in the certificate:

   ```yaml
   scrape_configs:
     - job_name: ztop
       scheme: https
       authorization:
         credentials_file: /etc/prometheus/ztop-token
       tls_config:
         ca_file: /etc/prometheus/ztop-agent-cert.pem
         server_name: localhost
       static_configs:
         - targets: ["host-a.example.com:7100"]
   ```

An agent without `--tls` answers on loopback only, and needs no token.

## Metrics

Every series has a `host` label. A reading that a machine does not give has
no series.

| Metric | Other labels | Meaning |
| --- | --- | --- |
| `ztop_host_up` | | 1 while the machine has a fresh sample |
| `ztop_host_info` | `system` | Always 1; the label names the operating system |
| `ztop_sample_timestamp_seconds` | | When the sample was taken, by the machine's clock |
| `ztop_uptime_seconds` | | Time since the machine started |
| `ztop_cpu_seconds_total` | `cpu`, `mode` | Time each core spent in each mode |
| `ztop_cpu_frequency_hertz` | `cpu` | Each core's frequency |
| `ztop_load_average` | `window` | Load average over `1m`, `5m`, or `15m` |
| `ztop_memory_total_bytes` | | Installed memory |
| `ztop_memory_bytes` | `kind` | Memory by kind; the kinds overlap |
| `ztop_swap_total_bytes`, `ztop_swap_used_bytes` | | Swap |
| `ztop_processes`, `ztop_threads`, `ztop_kernel_threads` | | Counts |
| `ztop_disk_read_bytes_total`, `ztop_disk_written_bytes_total` | `device` | Disk traffic |
| `ztop_filesystem_size_bytes`, `ztop_filesystem_used_bytes` | `device`, `mountpoint` | Mounted filesystems |
| `ztop_network_receive_bytes_total`, `ztop_network_transmit_bytes_total` | `interface` | Network traffic |
| `ztop_network_receive_packets_total`, `ztop_network_transmit_packets_total` | `interface` | Packets |
| `ztop_temperature_celsius` | `sensor` | Temperatures |
| `ztop_fan_speed_rpm` | `fan` | Fan speeds |
| `ztop_battery_charge_ratio`, `ztop_battery_power_watts` | | The battery |
| `ztop_power_watts` | `source` | Power, for the `system` and the parts that are measured |
| `ztop_gpu_busy_ratio`, `ztop_gpu_fan_ratio` | `gpu` | A graphics card's load and fan, from 0 to 1 |
| `ztop_gpu_memory_used_bytes`, `ztop_gpu_memory_total_bytes` | `gpu` | A graphics card's memory |
| `ztop_gpu_power_watts`, `ztop_gpu_temperature_celsius` | `gpu` | A graphics card's power and temperature |
| `ztop_apple_silicon_busy_ratio` | `part` | Load of the `e_cluster`, the `p_cluster`, and the `gpu` |
| `ztop_thermal_pressure_level` | | On a Mac, from 0 (none) to 3 (severe) |
| `ztop_pressure_ratio` | `resource`, `share`, `window` | Linux pressure stall information |

## Queries to Start From

How busy each machine's CPU is, from 0 to 1:

```promql
1 - avg by (host) (rate(ztop_cpu_seconds_total{mode="idle"}[5m]))
```

Filesystems more than 90% full:

```promql
ztop_filesystem_used_bytes / ztop_filesystem_size_bytes > 0.9
```

Machines that stopped answering their hub:

```promql
ztop_host_up == 0
```
