defmodule Mix.Tasks.Quill.Certs do
  @shortdoc "Creates TLS certificates: mix quill.certs [host_or_ip ...]"
  use Mix.Task

  @impl true
  def run(hosts), do: generate("certs", hosts)

  def generate(dir, hosts) do
    hosts = ["localhost", "127.0.0.1" | hosts]

    unless Enum.all?(hosts, &Regex.match?(~r/\A[A-Za-z0-9.:-]+\z/, &1)),
      do: Mix.raise("invalid host name")

    File.mkdir_p!(dir)
    File.chmod!(dir, 0o700)
    file = &Path.join(dir, &1)

    names =
      Enum.flat_map(hosts, fn host ->
        case :inet.parse_address(String.to_charlist(host)) do
          {:ok, _} -> ["IP:" <> host, "DNS:" <> host]
          _ -> ["DNS:" <> host]
        end
      end)

    File.write!(file.("ext.cnf"), """
    subjectAltName=#{Enum.join(Enum.uniq(names), ",")}
    basicConstraints=CA:FALSE
    keyUsage=critical,digitalSignature
    extendedKeyUsage=serverAuth
    authorityKeyIdentifier=keyid
    """)

    key = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"]

    openssl(
      ["req", "-x509", "-days", "825", "-subj", "/CN=Quill CA"] ++
        ["-addext", "keyUsage=critical,keyCertSign"] ++
        key ++ ["-keyout", file.("ca.key"), "-out", file.("ca.pem")]
    )

    openssl(
      ["req", "-subj", "/CN=Quill server"] ++
        key ++ ["-keyout", file.("server.key"), "-out", file.("server.csr")]
    )

    openssl(
      ["x509", "-req", "-days", "825", "-in", file.("server.csr"), "-CA", file.("ca.pem")] ++
        ["-CAkey", file.("ca.key"), "-CAcreateserial", "-extfile", file.("ext.cnf")] ++
        ["-out", file.("server.pem")]
    )

    File.chmod!(file.("server.key"), 0o600)
    # Without the CA key nobody can issue further certificates your clients trust.
    for name <- ["ca.key", "ca.srl", "server.csr", "ext.cnf"], do: File.rm(file.(name))
    Mix.shell().info("Wrote #{dir}/. Give clients ca.pem only.")
  end

  defp openssl(args) do
    case System.cmd("openssl", args, stderr_to_stdout: true) do
      {_, 0} -> :ok
      {output, _} -> Mix.raise("openssl failed: #{output}")
    end
  end
end
