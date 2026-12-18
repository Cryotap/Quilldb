defmodule Quill.Listener do
  @moduledoc false
  use GenServer

  def start_link(opts), do: GenServer.start_link(__MODULE__, opts)

  @impl true
  def init(opts) do
    {ip, port} = opts.address
    family = if tuple_size(ip) == 8, do: [:inet6, {:ipv6_v6only, true}], else: [:inet]

    options =
      family ++
        [
          :binary,
          ip: ip,
          packet: 4,
          packet_size: 4096,
          active: false,
          reuseaddr: true,
          versions: [:"tlsv1.3"],
          certfile: opts.certfile,
          keyfile: opts.keyfile,
          send_timeout: 60_000,
          send_timeout_close: true
        ]

    case :ssl.listen(port, options) do
      {:ok, socket} ->
        spawn_link(fn -> accept(socket, opts) end)
        {:ok, socket}

      {:error, reason} ->
        {:stop, reason}
    end
  end

  @impl true
  def handle_call(:port, _from, socket) do
    {:ok, {_, port}} = :ssl.sockname(socket)
    {:reply, port, socket}
  end

  defp accept(listener, opts) do
    case :ssl.transport_accept(listener) do
      {:ok, socket} -> hand_off(socket, opts)
      {:error, :closed} -> exit(:closed)
      {:error, _} -> Process.sleep(100)
    end

    accept(listener, opts)
  end

  defp hand_off(socket, opts) do
    with {:ok, {ip, _}} <- :ssl.peername(socket),
         {:ok, pid} <-
           Task.Supervisor.start_child(Quill.Tasks, fn ->
             receive do
               :go -> Quill.Connection.serve(socket, ip, opts)
             after
               5_000 -> :timeout
             end
           end),
         :ok <- Quill.Guard.admit(ip, pid),
         :ok <- :ssl.controlling_process(socket, pid) do
      send(pid, :go)
    else
      _ -> :ssl.close(socket)
    end
  end
end
