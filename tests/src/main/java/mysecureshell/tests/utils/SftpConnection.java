package mysecureshell.tests.utils;

import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.logging.Logger;

import org.junit.Assert;

import com.jcraft.jsch.ChannelSubsystem;
import com.jcraft.jsch.JSch;
import com.jcraft.jsch.JSchException;
import com.jcraft.jsch.Session;

import ch.ethz.ssh2.sftp.Packet;

public class SftpConnection
{
	public static int protocolVersion = 3;
	
	private static Logger	log = Logger.getLogger("SftpConnection");
	private Session		connection = null;
	private ChannelSubsystem session = null;
	public InputStream	is = null;
	public InputStream	isErr = null;
	public OutputStream	os = null;
	
	public SftpConnection(String host, String user, String pass) throws IOException
	{
		log.info("Connecting to " + host + " ...");
		JSch client = new JSch();
		String configuredPort = System.getenv("serverPort");
		int port = configuredPort == null ? 22 : Integer.parseInt(configuredPort);
		String knownHosts = System.getenv("serverKnownHosts");
		if (knownHosts == null)
			knownHosts = new File(System.getProperty("user.home"), ".ssh/known_hosts").getPath();

		try
		{
			client.setKnownHosts(knownHosts);
			connection = client.getSession(user, host, port);
			connection.setConfig("StrictHostKeyChecking", "yes");
			connection.setConfig("PreferredAuthentications", "password");
			connection.setPassword(pass.getBytes(StandardCharsets.UTF_8));
			connection.connect(10000);

			session = (ChannelSubsystem) connection.openChannel("subsystem");
			session.setSubsystem("sftp");
			session.setWantReply(true);
			is = session.getInputStream();
			isErr = session.getExtInputStream();
			os = session.getOutputStream();
			session.connect(10000);
		}
		catch (JSchException e)
		{
			disconnect();
			throw new IOException("Could not open SFTP session to " + host, e);
		}
		catch (IOException e)
		{
			disconnect();
			throw e;
		}
	}

	public void closeConnection() throws IOException
	{
		try
		{
			if (is != null)
				Assert.assertEquals("Unexpected data on the SFTP stream", 0, is.available());
			if (isErr != null)
				Assert.assertEquals("Unexpected data on the SSH error stream", 0, isErr.available());
		}
		finally
		{
			disconnect();
		}
	}

	private void disconnect()
	{
		if (session != null)
		{
			session.disconnect();
			session = null;
		}
		if (connection != null)
		{
			connection.disconnect();
			connection = null;
		}
		is = null;
		isErr = null;
		os = null;
	}

	private void sendMessage(int type, int requestId, byte[] msg, int off, int len) throws IOException
	{
		int	msglen = len + 1;

		if (type != Packet.SSH_FXP_INIT)
			msglen += 4;
		os.write(msglen >> 24);
		os.write(msglen >> 16);
		os.write(msglen >> 8);
		os.write(msglen);
		os.write(type);
		if (type != Packet.SSH_FXP_INIT)
		{
			os.write(requestId >> 24);
			os.write(requestId >> 16);
			os.write(requestId >> 8);
			os.write(requestId);
		}
		os.write(msg, off, len);
		os.flush();
	}
	
	public void sendMessage(int type, int requestId, byte[] msg) throws IOException
	{
		sendMessage(type, requestId, msg, 0, msg.length);
	}

	private void readBytes(byte[] buff, int pos, int len) throws IOException
	{
		while (len > 0)
		{
			int	count = is.read(buff, pos, len);
			
			Assert.assertFalse("Unexpected end of sftp stream.", count < 0);
			Assert.assertFalse("Underlying stream implementation is bogus!", (count == 0) || (count > len));
			len -= count;
			pos += count;
		}

	}

	public byte[] receiveMessage() throws IOException
	{
		return receiveMessage(34000);
	}
	
	private byte[] receiveMessage(int maxlen) throws IOException
	{
		byte[]	msglen = new byte[4];
		byte[]	msg;
		int		len;

		readBytes(msglen, 0, 4);
		len = (((msglen[0] & 0xff) << 24) | ((msglen[1] & 0xff) << 16) | ((msglen[2] & 0xff) << 8) | (msglen[3] & 0xff));
		Assert.assertFalse("Illegal sftp packet len: " + len, (len > maxlen) || (len <= 0));
		msg = new byte[len];
		readBytes(msg, 0, len);
		return msg;
	}
}
