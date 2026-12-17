defmodule Quill.Guard do
  @moduledoc "Connection limits and login rate limiting, per client address."
  use GenServer

  @max_total 200
  @max_per_ip 20
  @max_failures 5
  @window_ms 60_000

  def start_link(_), do: GenServer.start_link(__MODULE__, nil, name: __MODULE__)

  def admit(ip, pid), do: GenServer.call(__MODULE__, {:admit, ip, pid})

  @doc "Counts an attempt before the password is checked, so parallel guesses count too."
  def attempt(ip), do: GenServer.call(__MODULE__, {:attempt, ip})

  def success(ip), do: GenServer.cast(__MODULE__, {:success, ip})

  @impl true
  def init(_) do
    Process.send_after(self(), :prune, @window_ms)
    {:ok, %{conns: %{}, attempts: %{}}}
  end

  @impl true
  def handle_call({:admit, ip, pid}, _from, state) do
    same = Enum.count(state.conns, fn {_, other} -> other == ip end)

    if map_size(state.conns) < @max_total and same < @max_per_ip do
      ref = Process.monitor(pid)
      {:reply, :ok, put_in(state.conns[ref], ip)}
    else
      {:reply, :refuse, state}
    end
  end

  def handle_call({:attempt, ip}, _from, state) do
    now = now()

    {count, until} =
      case state.attempts[ip] do
        {count, until} when until > now -> {count, until}
        _ -> {0, now + @window_ms}
      end

    if count < @max_failures do
      {:reply, :ok, put_in(state.attempts[ip], {count + 1, until})}
    else
      {:reply, :refuse, state}
    end
  end

  @impl true
  def handle_cast({:success, ip}, state) do
    attempts =
      case state.attempts do
        %{^ip => {count, until}} -> Map.put(state.attempts, ip, {max(count - 1, 0), until})
        other -> other
      end

    {:noreply, %{state | attempts: attempts}}
  end

  @impl true
  def handle_info({:DOWN, ref, :process, _, _}, state),
    do: {:noreply, %{state | conns: Map.delete(state.conns, ref)}}

  def handle_info(:prune, state) do
    Process.send_after(self(), :prune, @window_ms)
    now = now()
    attempts = Map.filter(state.attempts, fn {_, {_, until}} -> until > now end)
    {:noreply, %{state | attempts: attempts}}
  end

  defp now, do: System.monotonic_time(:millisecond)
end
